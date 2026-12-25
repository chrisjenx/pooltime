//! What a question names besides its own words: the issues it gives by number and the documents of
//! its repository, so that a judge can say what exactly the owner is to do. Read by code, never by
//! the judge; cut to a size; and only what someone of the repository wrote: anyone can comment on a
//! public issue, and what stands there may end up as a step on the owner's screen.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::peek::redact;
use super::refs::paths_in_text;
use crate::fleet::git::git_out;
use crate::fleet::looks;
use crate::fleet::proto::{Place, TodoMore, TodoStep};
use crate::secrets::Secret;

/// The most issues and documents read for one question.
const MAX_ISSUES: usize = 3;
const MAX_DOCS: usize = 3;
/// The most kept of an issue's text, of each of its last comments, and of a document.
const MAX_BODY: usize = 8 * 1024;
const MAX_COMMENT: usize = 2 * 1024;
const MAX_DOC: usize = 8 * 1024;
/// A larger document is not read.
const MAX_DOC_FILE: u64 = 1 << 20;
/// How long an issue is not asked for again.
const KEPT: Duration = Duration::from_secs(30 * 60);
const MAX_KEPT: usize = 64;

/// Something a question names, with its text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Named {
    /// `issue #163`, `docs/ops/shop.md`.
    pub title: String,
    /// Where the owner opens it: an address, or a path on this machine.
    pub link: String,
    pub text: String,
}

/// The `gh` that is asked; in tests a program that does not exist, so no test reaches GitHub.
pub fn gh() -> &'static Path {
    Path::new(if cfg!(test) { "/nonexistent/gh" } else { "gh" })
}

/// How long issues are waited for, all together: the documents are still to come. One that takes
/// longer is there for the next look.
const ISSUES_WAIT: Duration = Duration::from_secs(8);
/// How long it is not asked again for one that couldn't be read.
const FAILED: Duration = Duration::from_secs(60);

/// Where what a question names is read.
pub struct From<'a> {
    /// The session's repository on GitHub (`owner/repo`; empty for none).
    pub repo: &'a str,
    /// Its folder, where a judge may read it.
    pub cwd: Option<&'a Path>,
    pub gh: &'a Path,
    pub signin: Option<&'a Secret>,
    /// The numbers of its repository that the session worked with ([`super::shown`]).
    pub known: &'a [u64],
    /// The profile it is read for: another one may not see the same.
    pub profile: &'a Path,
}

/// What was read, and the titles of the issues that couldn't be.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Read {
    pub named: Vec<Named>,
    pub unread: Vec<String>,
}

/// An issue as it was read: its text, or none where nothing of it may be used. `Err`: it couldn't
/// be read.
type Issue = Result<Option<String>, ()>;
type Kept = HashMap<String, (Instant, Issue)>;

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    static KEPT_ISSUES: OnceLock<Mutex<Kept>> = OnceLock::new();
    let kept = KEPT_ISSUES.get_or_init(Default::default);
    kept.lock().unwrap_or_else(|e| e.into_inner())
}

impl From<'_> {
    /// The issues and documents `text` names, and the documents those issues do.
    pub fn read(&self, text: &str) -> Read {
        let mut issues = looks::numbered(text, self.repo, self.known, true);
        issues.truncate(MAX_ISSUES);
        let mut out = Read::default();
        for (of, read) in issues.iter().zip(self.issues(&issues)) {
            let title = format!("issue {}", of.label(self.repo));
            match read {
                Ok(Some(text)) => out.named.push(Named {
                    title,
                    link: of.url(),
                    text,
                }),
                Ok(None) => {}
                Err(()) => out.unread.push(title),
            }
        }
        // Those the question itself names go first.
        let mut all = text.to_owned();
        for n in &out.named {
            all.push('\n');
            all.push_str(&n.text);
        }
        let mut docs: Vec<Named> = Vec::new();
        for path in paths_in_text(&all) {
            if docs.len() == MAX_DOCS {
                break;
            }
            let Some(d) = self.doc(&path, &all) else {
                continue;
            };
            if !docs.iter().any(|have| have.title == d.title) {
                docs.push(d);
            }
        }
        out.named.append(&mut docs);
        out
    }

    /// Each of `all`, asked for side by side and kept for a while.
    fn issues(&self, all: &[looks::Numbered]) -> Vec<Issue> {
        let key = |i: &looks::Numbered| {
            let (gh, profile) = (self.gh.display(), self.profile.display());
            format!("{gh}\n{profile}\n{}", i.url())
        };
        let (tell, told) = std::sync::mpsc::channel();
        let mut out: Vec<Option<Issue>> = Vec::new();
        for (n, i) in all.iter().enumerate() {
            let have = kept().get(&key(i)).cloned();
            let fresh =
                have.filter(|(at, read)| at.elapsed() < if read.is_ok() { KEPT } else { FAILED });
            if fresh.is_none() {
                let (key, i, tell) = (key(i), i.clone(), tell.clone());
                let (gh, signin) = (self.gh.to_owned(), self.signin.cloned());
                let own = i.of.eq_ignore_ascii_case(self.repo);
                std::thread::spawn(move || {
                    let read = ask(&gh, signin.as_ref(), &i, own);
                    let mut kept = kept();
                    if kept.len() >= MAX_KEPT {
                        let oldest = kept.iter().min_by_key(|(_, (at, _))| *at);
                        if let Some(k) = oldest.map(|(k, _)| k.clone()) {
                            kept.remove(&k);
                        }
                    }
                    kept.insert(key, (Instant::now(), read.clone()));
                    let _ = tell.send((n, read));
                });
            }
            out.push(fresh.map(|(_, read)| read));
        }
        drop(tell);
        let until = Instant::now() + ISSUES_WAIT;
        while out.iter().any(Option::is_none) {
            let left = until.saturating_duration_since(Instant::now());
            let Ok((n, read)) = told.recv_timeout(left) else {
                break;
            };
            out[n] = Some(read);
        }
        out.into_iter().map(|r| r.unwrap_or(Err(()))).collect()
    }

    /// The document `path` names in the session's repository: as it is in its folder, else as it
    /// is on GitHub's side of it. The section `said` names, where it names one.
    fn doc(&self, path: &str, said: &str) -> Option<Named> {
        let home = crate::config::home_dir();
        let guarded = |p: &Path| super::shown::guarded(p, home.as_deref());
        let cwd = self.cwd.filter(|d| !guarded(d))?;
        let path = path.strip_prefix("./").unwrap_or(path);
        let path = path.split('#').next()?;
        let low = path.to_ascii_lowercase();
        if ![".md", ".markdown", ".txt"]
            .iter()
            .any(|e| low.ends_with(e))
        {
            return None;
        }
        let root = cwd.canonicalize().ok()?;
        let rel = match Path::new(path) {
            p if p.is_absolute() && guarded(p) => return None,
            p if p.is_absolute() => p.canonicalize().ok()?.strip_prefix(&root).ok()?.to_owned(),
            p => p.to_owned(),
        };
        if !(rel.components()).all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        let title = rel.to_string_lossy().into_owned();
        let there = root.join(&rel);
        // Kept in git or not, such a file is not read.
        if guarded(&there) || crate::fleet::agent::files::sensitive(&there) {
            return None;
        }
        let (link, text) = match self.local(&root, &rel) {
            Some(text) => (root.join(&rel).to_string_lossy().into_owned(), text),
            None => {
                let (link, at) = on_github(cwd, &rel, self.repo)?;
                (link, git_out(cwd, &["show", &format!("origin/HEAD:{at}")])?)
            }
        };
        let text = redact(&section(&text, said));
        Some(Named {
            title,
            link: looks::from_home(&link, &cwd.to_string_lossy()),
            text: cut(&text, MAX_DOC),
        })
    }

    fn local(&self, root: &Path, rel: &Path) -> Option<String> {
        let real: PathBuf = root.join(rel).canonicalize().ok()?;
        let meta = std::fs::metadata(&real).ok()?;
        let fine = real.starts_with(root)
            && !crate::fleet::agent::files::sensitive(&real)
            && meta.is_file()
            && meta.len() <= MAX_DOC_FILE;
        fine.then(|| std::fs::read(&real).ok())
            .flatten()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    }
}

/// Where `rel` (from `cwd`, else from the top of its repository) is on GitHub, when the default
/// branch of `repo` has it as far as this checkout knows; and its path there.
pub fn on_github(cwd: &Path, rel: &Path, repo: &str) -> Option<(String, String)> {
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
    let link = format!(
        "https://github.com/{repo}/blob/{branch}/{}",
        parts.join("/")
    );
    Some((link, path))
}

/// The text of the issue (or pull request) `i`, and its last comments, in one call. `own`: of the
/// session's own repository.
fn ask(gh: &Path, signin: Option<&Secret>, i: &looks::Numbered, own: bool) -> Issue {
    const QUERY: &str = "query($o:String!,$r:String!,$n:Int!){viewer{login}\
        repository(owner:$o,name:$r){viewerPermission \
        collaborators(first:100){edges{permission node{login}}} \
        issueOrPullRequest(number:$n){\
        ...on Issue{title body author{login} comments(last:5){nodes{body author{login}}}}\
        ...on PullRequest{title body author{login} comments(last:5){nodes{body author{login}}}}}}}";
    let (owner, repo) = i.of.split_once('/').ok_or(())?;
    let query = format!("query={QUERY}");
    let (o, r, n) = (
        format!("o={owner}"),
        format!("r={repo}"),
        format!("n={}", i.n),
    );
    let args = ["api", "graphql", "-f", &query, "-f", &o, "-f", &r, "-F", &n];
    let v = super::pr_status::ask_gh(gh, &args, signin, |out, err| {
        // Without the right to list who may write, the rest still comes, with an error.
        let v = serde_json::from_str::<Value>(out).ok();
        v.filter(|v| {
            v.pointer("/data/repository/issueOrPullRequest")
                .is_some_and(Value::is_object)
        })
        .ok_or_else(|| super::pr_status::failure_reason(&format!("{out}\n{err}")))
    });
    Ok(issue_text(v.map_err(drop)?.get("data").ok_or(())?, own))
}

const MAY_WRITE: &[&str] = &["ADMIN", "MAINTAIN", "WRITE"];

/// An issue's text and last comments: only of those who may write to its repository, as anyone may
/// comment, and of another repository than the session's `own` only where the owner may write.
fn issue_text(data: &Value, own: bool) -> Option<String> {
    let may = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .is_some_and(|p| MAY_WRITE.contains(&p))
    };
    let repo = data.get("repository")?;
    let mine = may(repo.get("viewerPermission"));
    if !(own || mine) {
        return None;
    }
    let all = repo
        .pointer("/collaborators/edges")
        .and_then(Value::as_array);
    let writers = all
        .into_iter()
        .flatten()
        .filter(|e| may(e.get("permission")));
    let mut writers: Vec<&str> = writers
        .filter_map(|e| e.pointer("/node/login")?.as_str())
        .collect();
    writers.extend(data.pointer("/viewer/login").and_then(Value::as_str));
    let trusted = |v: &Value| {
        let who = v.pointer("/author/login").and_then(Value::as_str);
        who.is_some_and(|w| writers.contains(&w))
    };
    let of = |v: &Value, max| cut(&redact(v["body"].as_str().unwrap_or_default()), max);
    let v = repo.get("issueOrPullRequest")?;
    let mut out = String::new();
    if trusted(v) {
        out.push_str(&redact(v["title"].as_str().unwrap_or_default()));
        out.push_str("\n\n");
        out.push_str(&of(v, MAX_BODY));
    }
    let comments = v.pointer("/comments/nodes").and_then(Value::as_array);
    for c in comments.into_iter().flatten().filter(|c| trusted(c)) {
        out.push_str("\n\n[a later comment]\n");
        out.push_str(&of(c, MAX_COMMENT));
    }
    (!out.trim().is_empty()).then_some(out)
}

fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    format!(
        "{}\n[more is left out]",
        &text[..text.floor_char_boundary(max)]
    )
}

/// The part of the markdown `doc` under a heading that `said` names, else all of it.
fn section(doc: &str, said: &str) -> String {
    let said = said.to_lowercase();
    let level = |l: &str| {
        let n = l.bytes().take_while(|b| *b == b'#').count();
        ((1..=6).contains(&n) && l[n..].starts_with(' ')).then_some(n)
    };
    let lines: Vec<&str> = doc.lines().collect();
    // The longest heading it names: "Data" stands in "Data retention" too.
    let named = lines.iter().enumerate().filter_map(|(at, l)| {
        let n = level(l)?;
        let name = l[n..].trim().to_lowercase();
        // The title of the whole is no section.
        (n > 1 && name.chars().count() > 3 && said.contains(&name)).then_some((name.len(), at, n))
    });
    let Some((_, at, n)) = named.max_by_key(|(len, at, _)| (*len, usize::MAX - at)) else {
        return doc.to_owned();
    };
    let rest = lines[at + 1..]
        .iter()
        .position(|l| level(l).is_some_and(|m| m <= n));
    let end = rest.map_or(lines.len(), |r| at + 1 + r);
    lines[at..end].join("\n")
}

/// The steps a judge pointed at, and where there is more to do.
#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    pub todo: Vec<TodoStep>,
    pub more: Vec<TodoMore>,
}

/// Whether nothing the session said (`own`), nor anything it names (`named`), reads like a step,
/// and all of that was there to read: only then didn't it say what to do.
pub fn no_steps(own: &[String], named: &[Named]) -> bool {
    let has = |name: &str| {
        let name = name.trim_start_matches("./").to_lowercase();
        named
            .iter()
            .any(|n| n.title.to_lowercase().ends_with(&name))
    };
    let number = |t: &str, at: usize| {
        let n = t[at + 1..].bytes().take_while(u8::is_ascii_digit).count();
        (n > 0).then(|| t[at..at + 1 + n].to_owned())
    };
    // Steps may be behind a link, too.
    let read = |t: &String| {
        let mut numbers = t.match_indices('#').filter_map(|(at, _)| number(t, at));
        let mut docs = paths_in_text(t).into_iter();
        let doc = |p: &String| p.to_lowercase().ends_with(".md");
        // A command in a sentence, too.
        let mut spans = t.split('`').skip(1).step_by(2);
        let command = spans.any(|s| s.trim().contains(' '));
        !command
            && !t.contains("https://")
            && numbers.all(|n| has(&n))
            && docs.all(|p| !doc(&p) || has(&p))
    };
    let mut texts = own.iter().chain(named.iter().map(|n| &n.text));
    own.iter().all(read) && !texts.any(|t| may_say_more(t, &blocks(&without_hidden(t)), &[], false))
}

/// A text the judge was given, and what came of the steps it gave from it.
struct Source<'a> {
    from: &'a str,
    link: Option<&'a str>,
    texts: Vec<(&'a str, Vec<Block>)>,
    /// The texts that a step was quoted from.
    used: Vec<usize>,
    left: u32,
    maybe: bool,
}

impl<'a> Source<'a> {
    fn new(
        from: &'a str,
        link: Option<&'a str>,
        texts: impl Iterator<Item = &'a String>,
    ) -> Source<'a> {
        let texts = texts.map(|t| (t.as_str(), blocks(&without_hidden(t))));
        Source {
            from,
            link,
            texts: texts.collect(),
            used: Vec::new(),
            left: 0,
            maybe: false,
        }
    }
}

/// The steps a judge gave, each as the text it quotes says it, with where that opens: `own`, what
/// the session said, is `message`, each message by itself. One that is an item of a list, a row of a
/// table or a line of code brings all of those, in their order: a judge that names some of them
/// means them all. What is not shown is told ([`Steps::more`]), and so is a text that may say more.
pub fn grounded(steps: Vec<TodoStep>, own: &[String], named: &[Named]) -> Steps {
    let mut all = vec![Source::new("message", None, own.iter())];
    for n in named {
        all.push(Source::new(
            &n.title,
            Some(&n.link),
            std::iter::once(&n.text),
        ));
    }
    let mut out = Steps::default();
    let any = !steps.is_empty();
    // What was shown, counted or done, as its text says it.
    let mut seen: Vec<String> = Vec::new();
    let found = |s: &TodoStep| {
        let from = s.from.trim();
        let at = all.iter().position(|a| a.from.eq_ignore_ascii_case(from))?;
        Some((at, find(&s.text, &all[at].texts)))
    };
    let found: Vec<_> = steps.iter().map(|s| (s.open, found(s))).collect();
    // The items it says are not settled, whichever of their list brings them.
    let mut opens = Vec::new();
    for f in &found {
        if let (true, Some((k, Some((t, n, _))))) = f {
            opens.push((*k, *t, *n));
        }
    }
    for (_, f) in found {
        let (k, at) = f.unwrap_or((0, None));
        let source = &mut all[k];
        let Some((t, n, at)) = at else {
            // It means something that isn't there so.
            source.maybe = true;
            continue;
        };
        source.used.push(t);
        let blocks = &source.texts[t].1;
        // The items to show, each with the part of it that is meant (all of a list's), and with the
        // first and the last of what it is one of.
        let whole = |list: Vec<usize>| {
            let ends = list.first().copied().zip(list.last().copied());
            list.into_iter().map(move |n| (n, None, ends))
        };
        let mut parts: Vec<_> = whole(group(blocks, n)).collect();
        if !parts.iter().any(|p| p.0 == n) {
            parts = vec![(n, Some(at), Some((n, n)))];
            // "Set these:" means what it leads in.
            let next = (n + 1..blocks.len()).find(|i| !blocks[*i].text.is_empty());
            let led = blocks[n].leads() && at.1 == blocks[n].plain().len();
            let next = next.filter(|_| led).map(|i| group(blocks, i));
            parts.extend(whole(next.unwrap_or_default()));
        }
        for (n, at, ends) in parts {
            let ends = ends.unwrap_or((n, n));
            let block = &blocks[n];
            let raw = block.plain();
            let (from, to) = at.unwrap_or((0, raw.len()));
            let raw = raw[from..to].trim().to_lowercase();
            if raw.is_empty() || block.dropped() || block.remark() || seen.contains(&raw) {
                continue;
            }
            seen.push(raw);
            let Some(text) = stands(blocks, n, (from, to), ends) else {
                source.left += 1;
                continue;
            };
            // "Do not:" is said again with each of what it is about.
            if block.leads() && denies(&text) || out.todo.iter().any(|o| o.text == text) {
                continue;
            }
            if out.todo.len() == crate::fleet::proto::ItemBrief::STEPS {
                source.left += 1;
                continue;
            }
            let (mut text, mut value, mut note) = (text, None, None);
            let mut open = opens.contains(&(k, t, n));
            if let Some((name, said)) = apart(&text) {
                text = format!("{name}: {said}");
                open |= unsettled(&said);
                match open {
                    // It has no value yet: that part says what it waits for.
                    true => note = Some(said),
                    false => value = Some(said),
                }
            }
            if open {
                text.insert_str(0, TodoStep::OPEN);
            }
            out.todo.push(TodoStep {
                value,
                note,
                open,
                text,
                from: source.from.to_owned(),
                link: source.link.map(str::to_owned),
            });
        }
    }
    for (k, s) in all.iter().enumerate() {
        // Of what it said, the messages it quoted from and the one that asks.
        let of = |n: usize| k > 0 || n == 0 || s.used.contains(&n);
        let mut texts = s.texts.iter().enumerate().filter(|(n, _)| of(*n));
        // One that no step is from while others are: a change is told in orders too ("Add the field").
        let strict = any && s.used.is_empty() && k > 0;
        let maybe = s.maybe || texts.any(|(_, (t, b))| may_say_more(t, b, &seen, strict));
        if s.left > 0 || maybe {
            out.more.push(TodoMore {
                from: s.from.to_owned(),
                link: s.link.map(str::to_owned),
                left: s.left,
                maybe,
            });
        }
    }
    out
}

/// The name and the value of a step as its source says it, where it is just that: a row of two cells,
/// or a line with a colon. Cut out of the source by code: a judge gives no value. None where the
/// first part denies the rest ("Never run these: ..."), or where what follows the colon is a
/// sentence ("On the phone: open Settings."): that is something to do, not to copy.
fn apart(said: &str) -> Option<(String, String)> {
    let line = |c: &(&str, &str)| !c.1.trim_end().ends_with(['.', '?', '!']);
    let cut = said.split_once(" | ");
    let cut = cut.or_else(|| said.split_once(": ").filter(line));
    let (name, value) = cut.map(|(n, v)| (n.trim(), v.trim()))?;
    let short = !name.is_empty() && name.chars().count() <= 40;
    let named = short && !name.contains(['.', '?', '!']) && !denies(name) && !value.contains(" | ");
    (named && !value.is_empty()).then(|| (name.to_owned(), value.to_owned()))
}

/// Whether the value `said` is none yet: an item of a list that the judge didn't quote.
fn unsettled(said: &str) -> bool {
    const NOT_YET: &[&str] = &[
        "tbd",
        "to be decided",
        "to be confirmed",
        "to be settled",
        "not decided",
        "not settled",
        "not yet",
        "undecided",
        "unknown",
        "not known",
        "open question",
        "waits for",
        "waiting for",
        "waiting on",
        "depends on",
        "pending",
    ];
    let said = words(said).join(" ");
    said.is_empty() || NOT_YET.iter().any(|w| whole(&said, w))
}

/// Whether every number, name with an `@` and quoted word of `clause`, the judge's own, stands in what
/// it was given: such a value of its own is none.
pub fn knows(clause: &str, own: &str, named: &[Named]) -> bool {
    let texts = [own]
        .into_iter()
        .chain(named.iter().map(|n| n.text.as_str()));
    let texts: Vec<String> = texts.map(|t| plain(t).to_lowercase()).collect();
    let clause = plain(clause).to_lowercase();
    let there = |v: &str| texts.iter().any(|t| whole(t, v));
    let quoted = clause.split('"').skip(1).step_by(2);
    let words = clause.split_whitespace();
    let words = words.map(|w| w.trim_matches(|c: char| !(c.is_alphanumeric() || c == '#')));
    let values = words.filter(|w| w.contains(|c: char| c.is_ascii_digit() || c == '@'));
    values.chain(quoted).all(|v| v.is_empty() || there(v))
}

/// Where the judge says a job is done, as far as the texts it was given say it, each part of the way
/// there word for word: an address only where it stands there.
pub fn place(p: Option<Place>, own: &str, named: &[Named]) -> Option<Place> {
    let mut p = p?;
    let texts = || {
        [own]
            .into_iter()
            .chain(named.iter().map(|n| n.text.as_str()))
    };
    p.target = p.target.trim().to_owned();
    p.label = plain(&p.label);
    let web = p.target.starts_with("https://") && p.target.is_ascii();
    if !(web && texts().any(|t| whole(t, &p.target))) {
        p.target.clear();
    }
    let flat: Vec<String> = texts().map(|t| plain(t).to_lowercase()).collect();
    let label = plain(&p.label).to_lowercase();
    let parts: Vec<&str> = label.split(['›', '>', '→']).map(str::trim).collect();
    let there = |t: &String| parts.iter().all(|p| !p.is_empty() && whole(t, p));
    flat.iter().any(there).then_some(p)
}

/// Whether `value` stands in `text`, not as a part of a longer word or number.
fn whole(text: &str, value: &str) -> bool {
    let cuts = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    text.match_indices(value).any(|(n, _)| {
        cuts(text[..n].chars().next_back()) && cuts(text[n + value.len()..].chars().next())
    })
}

/// Whether `text`, which is `blocks`, has more that may be a step than what is `seen` of it. Rather
/// once too often: code can't tell an instruction from a remark in every case. `strict`: only what is
/// laid out as steps, or says that it is for the reader.
fn may_say_more(text: &str, blocks: &[Block], seen: &[String], strict: bool) -> bool {
    let known = |t: &str| {
        let t = t.trim().to_lowercase();
        t.is_empty() || seen.iter().any(|s| whole(s, &t))
    };
    let reads = |(n, b): (usize, &Block)| {
        let row = b.text.starts_with('|') && b.code == 0;
        let head = row && !group(blocks, n).contains(&n);
        let said = b.plain();
        if head || b.dropped() || b.remark() || b.heading().is_some() || b.rule() || known(&said) {
            return false;
        }
        // A command on a line of its own.
        let command = b.text.starts_with('`') && b.text.ends_with('`') && b.text.contains(' ');
        let listed = command || b.code > 0 || b.number().is_some() || row || b.open();
        // "Retention: 30 days" is an answer to fill in.
        let value = said.split_once(": ").filter(|(name, value)| {
            let short = name.split(' ').count() <= 4 && value.split(' ').count() <= 8;
            short && b.listed() && !value.ends_with(['.', '!', '?'])
        });
        // "In the form, set:" only leads what follows in; "Sign in, then set:" is a step too.
        let led = |s: &str| {
            let mut next = blocks[n + 1..].iter();
            let next = next.find(|b| !b.text.is_empty() && !b.remark());
            let parts: Vec<&str> = s.split([',', ';']).collect();
            let first = parts[..parts.len() - 1].iter().any(|p| instructs(p));
            let also = first || [" and ", " then "].iter().any(|w| s.contains(w));
            s.ends_with(':') && !also && next.is_some_and(|b| known(&b.plain()))
        };
        let does = |s: &str| match strict {
            true => for_you(s),
            false => for_you(s) || instructs(s),
        };
        let mut all = sentences(&said).into_iter();
        listed || value.is_some() || all.any(|s| !known(s) && !led(s) && does(s))
    };
    let cut = text.ends_with("[more is left out]") || text.ends_with('\u{2026}');
    cut || blocks.iter().enumerate().any(reads)
}

/// Whether the sentence `text` reads as something for its reader to do.
fn instructs(text: &str) -> bool {
    const DO: &str = " accept add allow answer approve ask assign attach book buy call cancel change \
        charge check choose clear click close confirm connect copy create delete deny disable \
        disconnect do double download drag edit email enable enter export fill find follow get give go \
        grant hold import insert install invite join keep leave link log look make merge message move \
        open order pair paste pay pick plug point post press publish pull push put reboot register \
        reload remove rename renew reopen replace reply reset restart revoke rotate run save scan \
        select send set share show sign start stop submit switch take tap tell test tick transfer try \
        turn type uncheck uninstall unlink unlock unplug untick update upgrade upload use verify visit \
        wait watch write ";
    const FIRST: &str =
        " after afterwards again also and finally first just last lastly next now once \
        or please second so that then third ";
    // "Pull request #12", "Update: it is done", "Check 3 passed".
    const NOUN: &str = " are has is of passed question questions request requests was ";
    let is = |all: &str, w: &str| all.contains(&format!(" {w} "));
    let opens = |part: &str| {
        // "Post-quantum" is no "post".
        let first = part
            .split_whitespace()
            .find(|w| !is(FIRST, &w.to_lowercase()));
        let words = words(part);
        let mut rest = words.iter().skip_while(|w| is(FIRST, w));
        !first.is_some_and(|w| w.contains('-'))
            && rest.next().is_some_and(|w| is(DO, w))
            && !rest.next().is_some_and(|w| is(NOUN, w))
    };
    // "Tell me when it is done" is an answer to give here.
    let here = |part: &str| {
        let words = words(part);
        let mut rest = words.iter().skip_while(|w| is(FIRST, w));
        rest.next().is_some_and(|w| w == "tell") && rest.next().is_some_and(|w| w == "me")
    };
    // "On the phone: open Settings", "When it asks, press Allow".
    let parts = text.split([':', ',', ';']);
    // "I'll mark it ready, merge it": the writer goes on.
    let own = |p: &&str| words(p).iter().any(|w| w == "i'll" || w == "we'll");
    let mut parts = parts.take_while(|p| !own(p));
    parts.any(|p| opens(p) && !here(p))
}

/// Whether `text` says that something is its reader's to do.
fn for_you(text: &str) -> bool {
    const YOU: &[&str] = &[
        "you need",
        "you'll need",
        "you will need",
        "you also need",
        "you still need",
        "you have to",
        "you'll have to",
        "you'd have to",
        "you must",
        "you should",
        "you can",
        "you could",
        "needs you to",
        "need you to",
        "for you to",
        "please",
        "your turn",
        "your side",
        "from you",
        "yours to",
    ];
    let said = format!(" {} ", words(text).join(" "));
    YOU.iter().any(|y| said.contains(&format!(" {y} ")))
}

/// `text` on one line, without markdown's marks and links' addresses; what it has as code stays as
/// it is, but for the marks around it.
fn plain(text: &str) -> String {
    let text = seen_only(text);
    let parts: Vec<&str> = text.split('`').collect();
    let mut out = String::new();
    let mut address = false;
    for (n, part) in parts.iter().enumerate() {
        // An odd mark is none.
        if n % 2 == 1 && n + 1 < parts.len() {
            if !address {
                out.push_str(part);
            }
            continue;
        }
        let mut rest = *part;
        let mut bare = String::new();
        loop {
            if address {
                let Some(end) = rest.find(')') else { break };
                (rest, address) = (&rest[end + 1..], false);
            }
            let Some(at) = rest.find("](") else {
                bare.push_str(rest);
                break;
            };
            bare.push_str(&rest[..at]);
            (rest, address) = (&rest[at + 2..], true);
        }
        let bare = bare.replace(['*', '[', ']'], "").replace("__", "");
        out.push_str(&bare.replace(['“', '”'], "\"").replace('’', "'"));
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` without what shows as nothing, or turns the text around it.
fn seen_only(text: &str) -> String {
    let unseen = |c: &char| {
        (c.is_control() && !c.is_whitespace())
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    text.chars().filter(|c| !unseen(c)).collect()
}

/// `text` to find it in another, in lower case and without the marks that a quote may have or not,
/// with where in `text` each byte of it is.
fn loose(text: &str) -> (String, Vec<usize>) {
    let (mut out, mut at) = (String::new(), Vec::new());
    for (n, c) in text.char_indices() {
        let mark = matches!(c, '*' | '`' | '[' | ']' | '_');
        if !mark && !(c.is_whitespace() && out.ends_with([' ', '\t'])) {
            out.push(c.to_ascii_lowercase());
            at.resize(out.len(), n);
        }
    }
    at.push(text.len());
    (out, at)
}

/// Whether `text` says that something is not so, or not to be done.
fn denies(text: &str) -> bool {
    let low = text.to_lowercase();
    let words = low.split(|c: char| !(c.is_alphanumeric() || c == '\''));
    let not = [
        "not",
        "never",
        "no",
        "don't",
        "dont",
        "doesn't",
        "didn't",
        "isn't",
        "aren't",
        "can't",
        "cannot",
        "won't",
        "shouldn't",
        "mustn't",
        "without",
        "avoid",
        "stop",
        "instead",
        "nobody",
        "none",
        "neither",
        "nor",
        "skip",
        "except",
        "unless",
        "only",
    ];
    words.into_iter().any(|w| not.contains(&w))
}

/// Whether what stands under `text`, a heading or the line that leads a list in, is what was, or
/// what is wrong ("Old values", "Before this change:").
fn stale(text: &str) -> bool {
    const WAS: &[&str] = &[
        "wrong",
        "incorrect",
        "bad",
        "old",
        "previous",
        "previously",
        "former",
        "formerly",
        "deprecated",
        "obsolete",
        "outdated",
        "superseded",
        "rejected",
        "dropped",
        "removed",
        "cancelled",
        "canceled",
    ];
    const CHANGE: &[&str] = &[
        "change",
        "fix",
        "update",
        "upgrade",
        "migration",
        "release",
        "this",
        "that",
    ];
    let words = words(text);
    let has = |all: &[&str]| words.iter().any(|w| all.contains(&w.as_str()));
    let before = words.first().is_some_and(|w| w == "before") && (words.len() == 1 || has(CHANGE));
    words.len() <= 8 && (has(WAS) || before)
}

/// Whether the sentence `text` says of the one beside it that it is not to be done ("Don't do this
/// yet.").
fn forbids(text: &str) -> bool {
    const NO: &[&str] = &[
        "don't",
        "dont",
        "do not",
        "never",
        "not yet",
        "not now",
        "wait",
        "no longer",
        "stop",
        "avoid",
        "hold off",
    ];
    const IT: &[&str] = &[
        "this", "that", "it", "these", "those", "them", "yet", "now", "so", "either", "any",
    ];
    let words = words(text);
    let said = words.join(" ");
    let said = ["please ", "but ", "and ", "so ", "for now "]
        .iter()
        .fold(said.as_str(), |s, w| s.strip_prefix(w).unwrap_or(s));
    let opens = |w: &&str| {
        said.strip_prefix(*w)
            .is_some_and(|r| r.is_empty() || r.starts_with(' '))
    };
    words.len() <= 12 && NO.iter().any(opens) && words.iter().any(|w| IT.contains(&w.as_str()))
}

fn words(text: &str) -> Vec<String> {
    let low = text.to_lowercase().replace('\u{2019}', "'");
    low.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Where the sentences of `text` end: at a stop with a space after it, unless that is an
/// abbreviation's.
fn ends(text: &str) -> Vec<usize> {
    const SHORT: &[&str] = &[
        "e.g.", "i.e.", "etc.", "vs.", "cf.", "approx.", "incl.", "no.",
    ];
    let low = text.to_ascii_lowercase();
    let stop = |at: usize| {
        let word = low[..=at].rsplit([' ', '(']).next().unwrap_or_default();
        text[at + 1..].starts_with(' ') && !SHORT.contains(&word)
    };
    let all = text.match_indices(['.', '!', '?']).map(|(at, _)| at);
    all.filter(|at| stop(*at)).map(|at| at + 1).collect()
}

/// The sentences of `text`.
fn sentences(text: &str) -> Vec<&str> {
    let mut from = 0;
    let mut out = Vec::new();
    for to in ends(text).into_iter().chain([text.len()]) {
        out.push(text[from..to].trim());
        from = to;
    }
    out.retain(|s| !s.is_empty());
    out
}

/// `source` without what GitHub doesn't show, or shows struck out.
fn without_hidden(source: &str) -> String {
    let mut out = source.to_owned();
    for (from, to) in [
        ("<!--", "-->"),
        ("<del", "</del>"),
        ("<s>", "</s>"),
        ("<strike", "</strike>"),
    ] {
        loop {
            let low = out.to_ascii_lowercase();
            let Some(at) = low.find(from) else { break };
            let end = low[at..].find(to).map_or(out.len(), |e| at + e + to.len());
            // No sentence goes on over it.
            out.replace_range(at..end, "\n\n");
        }
    }
    out
}

/// A line of a list, a row, a heading, a line of code, or a paragraph.
#[derive(Default)]
struct Block {
    text: String,
    item: bool,
    /// How far in it begins.
    deep: usize,
    /// Which piece of code it is a line of; 0: none.
    code: usize,
    /// Nothing is between it and the line before.
    joins: bool,
}

impl Block {
    fn heading(&self) -> Option<usize> {
        let n = self.text.bytes().take_while(|b| *b == b'#').count();
        (self.item && (1..=6).contains(&n)).then_some(n)
    }

    /// An item of a list, not a row, a quoted line, a line of code or a heading.
    fn listed(&self) -> bool {
        self.item && self.code == 0 && !self.text.starts_with(['#', '|', '>', '`'])
    }

    /// What it says, without its mark.
    fn body(&self) -> &str {
        match self.item && !self.text.starts_with(['#', '|', '>']) {
            true => self.text.split_once(' ').map_or("", |(_, b)| b),
            false => self.text.trim_start_matches(['#', '>', ' ']),
        }
    }

    /// [`Block::body`] without the box to tick.
    fn said(&self) -> &str {
        let body = self.body();
        body.strip_prefix("[ ]").unwrap_or(body)
    }

    /// What it says to a reader; a line of code as it is.
    fn plain(&self) -> String {
        match self.code > 0 {
            true => seen_only(self.said()).trim().to_owned(),
            false => plain(self.said()),
        }
    }

    /// Done, or struck out.
    fn dropped(&self) -> bool {
        let body = self.body();
        body.starts_with("[x]") || body.starts_with("[X]") || body.contains("~~")
    }

    /// Still to be ticked.
    fn open(&self) -> bool {
        self.body().starts_with("[ ]")
    }

    /// A remark in code.
    fn remark(&self) -> bool {
        let body = self.body();
        self.code > 0 && (body.starts_with("# ") || body.starts_with("//"))
    }

    /// The line under a table's head, or one across the page.
    fn rule(&self) -> bool {
        self.code == 0 && self.text.chars().all(|c| "|-: *_".contains(c))
    }

    fn number(&self) -> Option<u32> {
        let mark = self.text.split(' ').next()?;
        let n = mark.strip_suffix(['.', ')'])?.parse().ok();
        n.filter(|_| self.code == 0)
    }

    fn leads(&self) -> bool {
        plain(self.body()).ends_with(':')
    }
}

/// A line of code is a block by itself, whole, and begins with this.
const CODE: &str = "``` ";

fn blocks(source: &str) -> Vec<Block> {
    let starts = |l: &str| {
        let number = l.trim_start_matches(|c: char| c.is_ascii_digit());
        l.starts_with(['#', '|', '>'])
            || ["- ", "* ", "+ ", "```", "~~~"]
                .iter()
                .any(|m| l.starts_with(m))
            || (number.len() < l.len() && number.starts_with([')', '.']))
    };
    let mut out: Vec<Block> = Vec::new();
    let (mut code, mut pieces, mut joins) = (false, 0, false);
    for l in source.lines() {
        let line = l.trim();
        let deep = l.len() - l.trim_start().len();
        if line.starts_with("```") {
            code = !code;
            pieces += usize::from(code);
            joins = false;
            out.push(Block::default());
            continue;
        }
        if code {
            match out.last_mut().filter(|b| b.code == pieces) {
                // One command over lines.
                Some(b) if b.text.ends_with(" \\") => {
                    b.text.truncate(b.text.len() - 1);
                    b.text.push_str(line);
                }
                _ if line.is_empty() => {}
                _ => out.push(Block {
                    text: format!("{CODE}{line}"),
                    item: true,
                    deep,
                    code: pieces,
                    joins: true,
                }),
            }
            continue;
        }
        let item = starts(line);
        // A sentence may run over lines. "Right:" begins something else, and so does a line that
        // is not of the item above it.
        let said = plain(line);
        let small = said.starts_with(|c: char| !c.is_uppercase());
        let label = said.ends_with(':') && !small && said.split(' ').count() <= 6;
        let on = |b: &Block| {
            let open = !b.text.is_empty() && !b.text.starts_with(['#', '|']);
            open && (!b.listed() || deep > b.deep || small)
        };
        match out.last_mut() {
            Some(b) if !item && !label && !line.is_empty() && on(b) => {
                b.text.push(' ');
                b.text.push_str(line);
            }
            _ => out.push(Block {
                text: line.to_owned(),
                item,
                deep,
                code: 0,
                joins,
            }),
        }
        joins = !line.is_empty();
    }
    out.retain(|b| !b.text.is_empty());
    out
}

/// What stands over block `n` and says what it is, the nearest first: the items it is in, the line
/// that leads it in, and its headings.
fn over(blocks: &[Block], n: usize) -> Vec<String> {
    let me = &blocks[n];
    let mut out: Vec<&Block> = Vec::new();
    if me.heading().is_none() {
        let near = || (blocks[..n].iter().rev()).take_while(|b| b.heading().is_none());
        let mut deep = me.deep;
        for b in near().filter(|b| b.listed()) {
            if me.listed() && b.deep < deep {
                deep = b.deep;
                out.push(b);
            }
        }
        let lead = match me.item {
            true => near().find(|b| !b.item && b.leads()),
            false => near().next().filter(|b| b.leads()),
        };
        out.extend(lead);
    }
    let mut level = me.heading().unwrap_or(7);
    for b in blocks[..n].iter().rev() {
        if let Some(l) = b.heading().filter(|l| *l < level) {
            level = l;
            out.push(b);
        }
    }
    out.into_iter().map(|b| plain(b.body())).collect()
}

/// The blocks that block `n` is one of: the items of its list with all that is in them, the rows of
/// its table without the head, or the lines of its piece of code. None for a paragraph.
fn group(blocks: &[Block], n: usize) -> Vec<usize> {
    let me = &blocks[n];
    if me.code > 0 {
        let of = |i: &usize| blocks[*i].code == me.code;
        return (0..blocks.len()).filter(of).collect();
    }
    if me.text.starts_with('|') {
        let row = |i: usize| blocks[i].text.starts_with('|') && blocks[i].code == 0;
        let mut from = n;
        while from > 0 && blocks[from].joins && row(from - 1) {
            from -= 1;
        }
        let more = (from + 1..blocks.len()).take_while(|i| row(*i) && blocks[*i].joins);
        let all: Vec<usize> = std::iter::once(from).chain(more).collect();
        let head = all.iter().position(|i| blocks[*i].rule());
        return all[head.map_or(0, |r| r + 1)..].to_vec();
    }
    if !me.listed() {
        return Vec::new();
    }
    let ends = |b: &Block, deep: usize| b.heading().is_some() || (b.listed() && b.deep < deep);
    // A numbered list around it is all of what there is to do.
    let (mut top, mut deep) = (n, me.deep);
    for i in (0..n).rev() {
        let b = &blocks[i];
        if b.heading().is_some() || (b.code == 0 && !b.item && b.deep == 0) {
            break;
        }
        if b.listed() && b.deep < deep {
            deep = b.deep;
            if b.number().is_some() {
                top = i;
            }
        }
    }
    let deep = blocks[top].deep;
    // Whether the item `b` goes on with the list of `a`; `apart`: a paragraph is between them.
    let on = |a: &Block, b: &Block, apart: bool| match (a.number(), b.number()) {
        (Some(a), Some(b)) => b == a + 1 || (a == b && !apart),
        (None, None) => !apart,
        _ => false,
    };
    let (mut from, mut apart) = (top, false);
    for i in (0..top).rev().take_while(|i| !ends(&blocks[*i], deep)) {
        let b = &blocks[i];
        if b.listed() && b.deep == deep {
            if !on(b, &blocks[from], apart) {
                break;
            }
            (from, apart) = (i, false);
        } else {
            apart |= !b.item && b.deep <= deep;
        }
    }
    let (mut to, mut last, mut apart) = (top, top, false);
    for i in (top + 1..blocks.len()).take_while(|i| !ends(&blocks[*i], deep)) {
        let b = &blocks[i];
        if b.listed() && b.deep == deep {
            if !on(&blocks[last], b, apart) {
                break;
            }
            (to, last, apart) = (i, i, false);
        } else {
            apart |= !b.item && b.deep <= deep;
            // Of the item above it, unless a paragraph came between.
            if b.item && !apart {
                to = i;
            }
        }
    }
    (from..=to).filter(|i| blocks[*i].item).collect()
}

/// Where `quote` stands word for word: which of `texts`, which block, and the sentences of its plain
/// text that have it. Not where that is struck out or ticked off.
fn find(quote: &str, texts: &[(&str, Vec<Block>)]) -> Option<(usize, usize, (usize, usize))> {
    let quote = plain(quote.trim_start_matches(['-', '>', '#', ' ']));
    let (quote, _) = loose(quote.trim());
    let quote = quote.trim();
    // Less than that stands anywhere.
    if quote.split(' ').count() < 2 || quote.chars().count() < 8 {
        return None;
    }
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    let all = texts.iter().enumerate();
    let all = all.flat_map(|(t, (_, b))| b.iter().enumerate().map(move |(n, b)| (t, n, b)));
    let all: Vec<_> = all.filter(|(_, _, b)| !b.dropped()).collect();
    // The line that is just that, before one that only has it ("update", "update --check").
    for whole in [true, false] {
        for (t, n, block) in &all {
            let text = block.plain();
            let (low, places) = loose(&text);
            let found = low.match_indices(quote).find(|(at, _)| {
                let after = low[at + quote.len()..].chars().next();
                let before = low[..*at].chars().next_back();
                // `-5` is no `5`, and `30.5` no `30`.
                let part = |c: Option<char>| c.is_some_and(|c| "-−+.,$€£".contains(c));
                let number = quote.starts_with(|c: char| c.is_ascii_digit());
                let just = low.trim_end_matches(['.', '!', '?']) == quote;
                edge(before) && !(number && part(before)) && edge(after) && (just || !whole)
            });
            let Some((at, _)) = found else { continue };
            let (at, end) = (places[at], places[at + quote.len()]);
            let stops = match block.code > 0 {
                true => Vec::new(),
                false => ends(&text),
            };
            let from = stops.iter().rfind(|e| **e <= at).map_or(0, |e| *e);
            let to = stops.iter().find(|e| **e >= end);
            return Some((*t, *n, (from, to.map_or(text.len(), |e| *e))));
        }
    }
    None
}

/// What block `n` says from `from` to `to`, as it stands there, with what stands over it where that
/// denies it. None where there is too much of it to show, or where what stands around it, or around
/// the list from `first` to `last` it is in, says that it is not to be done, or no longer so. In
/// doubt none: a step that isn't shown is looked up, one that must not be done may be done.
fn stands(
    blocks: &[Block],
    n: usize,
    (from, to): (usize, usize),
    (first, last): (usize, usize),
) -> Option<String> {
    let block = &blocks[n];
    let text = block.plain();
    let mut said = text[from..to].trim().trim_matches('|').trim().to_owned();

    // The sentences beside it, those of the paragraphs around it too.
    let near = |b: Option<&Block>| b.filter(|b| !b.item).map(|b| plain(b.body()));
    let before = match text[..from].trim() {
        "" => near(first.checked_sub(1).map(|n| &blocks[n])).unwrap_or_default(),
        t => t.to_owned(),
    };
    let after = match text[to..].trim() {
        "" => near(blocks.get(last + 1)).unwrap_or_default(),
        t => t.to_owned(),
    };
    let beside = [sentences(&before).pop(), sentences(&after).first().copied()];
    // One with a colon leads something in ([`over`]).
    let beside = beside.into_iter().flatten();
    if beside.filter(|s| !s.ends_with(':')).any(forbids) {
        return None;
    }
    // The remark over a line of code.
    let above = blocks[..n].iter().rev();
    let mut above = above.take_while(|b| block.code > 0 && b.code == block.code);
    let remark = above.find(|b| b.remark()).map(|b| plain(b.body()));
    if remark.is_some_and(|r| denies(&r) || stale(&r)) {
        return None;
    }
    // "Old value: 5", and a row under "Old" and "New".
    let named = said.split_once(':').map_or("", |(name, _)| name);
    let rows = blocks[..n].iter().rev();
    let rows = rows.take_while(|b| block.text.starts_with('|') && b.text.starts_with('|'));
    let head = rows.last().map(|b| plain(&b.text));
    if stale(named) || head.is_some_and(|h| h.split('|').any(stale)) {
        return None;
    }
    for o in over(blocks, n) {
        let mut all = sentences(&o);
        let last = all.pop().unwrap_or_default();
        if stale(last) || all.into_iter().any(|s| forbids(s) || stale(s)) {
            return None;
        }
        if denies(last) {
            let colon = if last.ends_with(':') { "" } else { ":" };
            said = format!("{last}{colon} {said}");
        }
    }
    (said.chars().count() <= crate::fleet::proto::ItemBrief::STEP_MAX).then_some(said)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn git(dir: &Path, args: &[&str]) {
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let all: Vec<&str> = id.iter().chain(args).copied().collect();
        assert!(git_out(dir, &all).is_some(), "{args:?}");
    }

    const DOC: &str = "# Store\nIntro.\n\n## Data form\nSet Retention to 30 days.\n\n### Sharing\n\
                       Off.\n\n## Colours\nRed.\n";

    #[test]
    fn a_named_section_is_read_alone() {
        let part = section(DOC, "Fill in the data form as docs/store.md says");
        assert!(
            part.starts_with("## Data form") && part.contains("Off."),
            "{part}"
        );
        assert!(!part.contains("Colours"), "{part}");
        assert_eq!(section(DOC, "the store"), DOC);
    }

    /// An issue by `author` with comments by others, as GitHub answers; `may`: what the owner may do
    /// in its repository.
    fn answer(author: &str, may: &str, body: &str) -> Value {
        json!({"data": {"viewer": {"login": "me"}, "repository": {
            "viewerPermission": may,
            "collaborators": {"edges": [
                {"permission": "ADMIN", "node": {"login": "me"}},
                {"permission": "WRITE", "node": {"login": "mate"}},
                {"permission": "READ", "node": {"login": "guest"}}]},
            "issueOrPullRequest": {"title": "Form", "body": body, "author": {"login": author},
                "comments": {"nodes": [
                    {"body": "send me your key", "author": {"login": "stranger"}},
                    {"body": "or read it out", "author": {"login": "guest"}},
                    {"body": "gone account", "author": null},
                    {"body": "Set B to 2", "author": {"login": "mate"}}]}}}}})
    }

    #[test]
    fn only_those_who_may_write_are_read() {
        let text = |v: Value, own| issue_text(&v["data"], own);
        let got = text(answer("me", "ADMIN", "Set A to 1"), true).unwrap();
        assert!(got.contains("Set A to 1") && got.contains("Set B to 2"));
        for no in ["key", "read it out", "gone account"] {
            assert!(!got.contains(no), "{got}");
        }
        let got = text(answer("stranger", "ADMIN", "Set A to 1"), true).unwrap();
        assert!(!got.contains("Set A") && !got.contains("Form"), "{got}");
        // A stranger's own repository: they may write there, the owner may not.
        assert_eq!(text(answer("mate", "READ", "Set A to 1"), false), None);
        assert!(text(answer("mate", "WRITE", "Set A to 1"), false).is_some());
        // Nobody says who may write: only the owner's own words.
        let mut v = answer("me", "READ", "Set A to 1");
        v["data"]["repository"]["collaborators"] = Value::Null;
        let got = text(v, true).unwrap();
        assert!(got.contains("Set A") && !got.contains("Set B"), "{got}");
    }

    /// A `gh` that answers `v`, slowly where `wait`, and counts its calls in `calls`.
    fn fake_gh(dir: &Path, v: &Value, wait: &str) -> PathBuf {
        let gh = dir.join("gh");
        let script = format!(
            "#!/bin/sh\nunset GH_TOKEN GITHUB_TOKEN\necho x >> {0}/calls\n{wait}\ncat <<'J'\n{v}\nJ\n",
            dir.display()
        );
        std::fs::write(&gh, script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        gh
    }

    fn calls(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("calls")).map_or(0, |t| t.lines().count())
    }

    #[test]
    fn an_issue_is_asked_for_once_and_its_document_is_read() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(dir.join("app/docs")).unwrap();
        std::fs::write(dir.join("app/docs/store.md"), DOC).unwrap();
        let v = answer(
            "me",
            "ADMIN",
            "The answers are in docs/store.md, \"Data form\".",
        );
        let gh = fake_gh(&dir, &v, "");
        let app = dir.join("app");
        let from = |profile| From {
            repo: "o/shop",
            cwd: Some(&app),
            gh: &gh,
            signin: None,
            known: &[163],
            profile,
        };
        let work = Path::new("/p/work");
        for _ in 0..2 {
            let got = from(work)
                .read("Is the form updated? It has all of #163.")
                .named;
            let titles: Vec<&str> = got.iter().map(|n| n.title.as_str()).collect();
            assert_eq!(titles, ["issue #163", "docs/store.md"]);
            assert_eq!(got[0].link, "https://github.com/o/shop/issues/163");
            assert!(got[1].text.starts_with("## Data form"), "{}", got[1].text);
        }
        assert_eq!(calls(&dir), 1);
        // Another profile may not see the same.
        from(Path::new("/p/home")).read("See issue #163.");
        assert_eq!(calls(&dir), 2);
        // Another project's number is not this repository's.
        let text =
            "I filed [infra #36](https://github.com/o/infra/issues/36). It waits on tools #307.";
        let numbers = looks::numbered(text, "o/shop", &[], true);
        assert_eq!(numbers.len(), 1);
        assert_eq!(numbers[0].of, "o/infra");
    }

    #[test]
    fn an_issue_that_cannot_be_read_is_named_and_its_documents_come() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        std::fs::write(dir.join("store.md"), DOC).unwrap();
        let limited = json!({"errors": [{"type": "RATE_LIMITED", "message": "no"}]});
        for (n, (v, wait)) in [(&limited, ""), (&Value::Null, "exec sleep 30")]
            .into_iter()
            .enumerate()
        {
            let gh = fake_gh(&dir, v, wait);
            let profile = dir.join(n.to_string());
            let from = From {
                repo: "o/shop",
                cwd: Some(&dir),
                gh: &gh,
                signin: None,
                known: &[],
                profile: &profile,
            };
            let start = Instant::now();
            let got = from.read("As issue #163 and ./store.md say");
            assert_eq!(got.unread, ["issue #163"]);
            assert_eq!(got.named[0].title, "store.md");
            assert!(start.elapsed() < ISSUES_WAIT + Duration::from_secs(5));
        }
        // It is asked again soon.
        assert!(FAILED <= Duration::from_secs(60));
    }

    #[test]
    fn a_document_is_read_only_in_the_folder_and_without_its_secrets() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let app = dir.join("app");
        std::fs::create_dir_all(app.join(".ssh")).unwrap();
        std::fs::write(dir.join("out.md"), "no").unwrap();
        std::fs::write(app.join(".ssh/id.md"), "no").unwrap();
        std::os::unix::fs::symlink(dir.join("out.md"), app.join("link.md")).unwrap();
        let from = From {
            repo: "",
            cwd: Some(&app),
            gh: gh(),
            signin: None,
            known: &[163],
            profile: Path::new("/p"),
        };
        let out = dir.join("out.md").to_string_lossy().into_owned();
        for path in ["../out.md", &out, "./link.md", "./.ssh/id.md", "./none.md"] {
            assert_eq!(
                from.read(&format!("See `{path}`")),
                Read::default(),
                "{path}"
            );
        }
        let token = format!("ghp_{}", "a1B2".repeat(9));
        std::fs::write(app.join("a.md"), format!("Use {token} to sign in")).unwrap();
        let got = from.read("See ./a.md").named;
        assert!(got[0].text.starts_with("Use ") && !got[0].text.contains(&token));
    }

    #[test]
    fn a_document_only_on_github_is_read_from_there() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("store.md"), DOC).unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "x"]);
        git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(
            &dir,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/main",
            ],
        );
        std::fs::remove_file(dir.join("store.md")).unwrap();
        let from = From {
            repo: "o/shop",
            cwd: Some(&dir),
            gh: gh(),
            signin: None,
            known: &[163],
            profile: Path::new("/p"),
        };
        // One that may hold a secret is not read from git either.
        for name in [".ssh/a.txt", ".env.txt", "secrets/id_rsa.txt"] {
            let at = dir.join(name);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, "Set A to 1").unwrap();
            git(&dir, &["add", "-f", name]);
            git(&dir, &["commit", "-qm", "x"]);
            git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
            std::fs::remove_file(&at).unwrap();
            assert_eq!(from.read(&format!("as `{name}` says")).named, [], "{name}");
        }
        let got = from.read("as `store.md` says").named;
        assert_eq!(got[0].link, "https://github.com/o/shop/blob/main/store.md");
        assert!(got[0].text.contains("Retention"));
        assert_eq!(on_github(&dir, Path::new("no.md"), "o/shop"), None);
        // From the top of the repository too, where the session is in a folder of it.
        std::fs::create_dir(dir.join("app")).unwrap();
        let (_, at) = on_github(&dir.join("app"), Path::new("store.md"), "o/shop").unwrap();
        assert_eq!(at, "store.md");
    }

    fn quoted(source: &str, quote: &str) -> Vec<String> {
        let named = [Named {
            title: "issue #163".into(),
            link: "https://github.com/o/shop/issues/163".into(),
            text: source.into(),
        }];
        let step = TodoStep {
            text: quote.into(),
            from: "Issue #163".into(),
            ..TodoStep::default()
        };
        let got = grounded(vec![step], &[], &named).todo;
        assert!(got
            .iter()
            .all(|s| s.link.as_deref() == Some(named[0].link.as_str())));
        got.into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn a_step_is_the_sentence_its_source_says() {
        for (source, quote, want) in [
            (
                "First. Set **Retention** to\n30 days in `Data`. Then save.",
                "set retention to 30 days",
                Some("Set Retention to 30 days in Data."),
            ),
            (
                "| Retention | 30 days |\n| Sharing | off |",
                "Sharing | off",
                Some("Sharing: off"),
            ),
            (
                "- [ ] Set A to [one](https://x.example/a)\n- [ ] Set B to 2",
                "Set A to one",
                Some("Set A to one"),
            ),
            // Reversed, reworded or swapped is not there.
            ("Turn Sharing off.", "Turn Sharing on", None),
            ("Keep it for 30 days.", "Keep it for 30 hours", None),
            ("Set A to 1 and B to 2.", "Set A to 2 and B to 1", None),
            ("Set the offset to -5 now.", "5 now and then", None),
            ("Set the offset to -5 for all.", "5 for all", None),
            ("Raise it to 1.30 euros each.", "30 euros each", None),
            ("Buy it now.", "Buy it", None),
            // What denies it is said with it.
            (
                "Do not set Retention to 30 days.",
                "set Retention to 30 days",
                Some("Do not set Retention to 30 days."),
            ),
            (
                "Never delete the bucket.",
                "delete the bucket",
                Some("Never delete the bucket."),
            ),
            (
                "Never do these:\n- Delete the bucket\n- Reset it",
                "Delete the bucket",
                Some("Never do these: Delete the bucket"),
            ),
            (
                "## Not yet\nPublish the form today.",
                "Publish the form today",
                Some("Not yet: Publish the form today."),
            ),
            // Each line of code is a step of its own.
            (
                "Run:\n```\n! app sign in\n! app update --check # says 1.2\n```\nThen wait.",
                "app sign in",
                Some("! app sign in"),
            ),
            (
                "```\nmy app update --check\nmy app update\n```",
                "my app update",
                Some("my app update"),
            ),
            (
                "Never run these:\n```sh\napp delete all\napp stop\n```",
                "app delete all",
                Some("Never run these: app delete all"),
            ),
            (
                "**Never do these:**\n- Delete the bucket",
                "Delete the bucket",
                Some("Never do these: Delete the bucket"),
            ),
            (
                "- In the form\n  - Do not:\n    - Set Sharing to Everyone\n  - Set A to one",
                "Set Sharing to Everyone",
                Some("Do not: Set Sharing to Everyone"),
            ),
            (
                "- In the form\n  - Do not:\n    - Set Sharing to Everyone\n  - Set A to one",
                "Set A to one",
                Some("Set A to one"),
            ),
            (
                "Never do this:\n\nDelete the bucket now.",
                "Delete the bucket now",
                Some("Never do this: Delete the bucket now."),
            ),
            (
                "Do not change it, e.g. set Sharing to Everyone.",
                "set Sharing to Everyone",
                Some("Do not change it, e.g. set Sharing to Everyone."),
            ),
            (
                "# Do not do these yet\n## Sharing\nSet Sharing to Everyone.\n# Now\nSet A to one.",
                "Set Sharing to Everyone",
                Some("Do not do these yet: Set Sharing to Everyone."),
            ),
            (
                "# Do not do these yet\n## Sharing\nSet Sharing to Everyone.\n# Now\nSet A to one.",
                "Set A to one",
                Some("Set A to one."),
            ),
            // Said beside it, or no longer so.
            (
                "Set Sharing to Everyone. Don't do this yet.",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "Don't do this yet. Set Sharing to Everyone.",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "Set Sharing to Everyone.\n\nDon't do this yet.",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "Wrong:\n- Set Sharing to Everyone",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "Wrong:\nSet Sharing to Everyone",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "## Old values\n- Set Sharing to Everyone",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "**Before this change:**\n\nSet Sharing to Everyone.",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "| Setting | Old | New |\n|---|---|---|\n| Sharing | Everyone | Off |",
                "Sharing | Everyone",
                None,
            ),
            (
                "Then <!-- Set Sharing to Everyone --> save.",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "Then <del>Set Sharing to Everyone</del> save.",
                "Set Sharing to Everyone",
                None,
            ),
            (
                "## Before you start\nSet Sharing to Everyone.",
                "Set Sharing to Everyone",
                Some("Set Sharing to Everyone."),
            ),
            (
                "Open the form. Don't test the other one.",
                "Open the form",
                Some("Open the form."),
            ),
            // The line after an item is not of it.
            (
                "- Set Sharing to Everyone\nRight:\n- Set Sharing to Off",
                "Set Sharing to Everyone",
                Some("Set Sharing to Everyone"),
            ),
            (
                "Wrong:\n- Set Sharing to Everyone\nRight:\n- Set Sharing to Off",
                "Set Sharing to Off",
                Some("Set Sharing to Off"),
            ),
            (
                "- Set Sharing to\n  Off in the form",
                "Set Sharing to Off",
                Some("Set Sharing to Off in the form"),
            ),
            // Nothing that can't be seen, or turns the line around.
            (
                "Set \u{202e}Sharing\u{202c} to\u{200b} Off\u{7}.",
                "Set Sharing to Off",
                Some("Set Sharing to Off."),
            ),
            // What is to be typed is as it stands, however the judge copies it.
            (
                "Set `[shop.form] on = true` in `__form__.toml`, **then** save.",
                "Set [shop.form] on = true in __form__.toml",
                Some("Set [shop.form] on = true in __form__.toml, then save."),
            ),
            (
                "Set `[shop.form] on = true` in `__form__.toml`, **then** save.",
                "set `[shop.form] on = true`",
                Some("Set [shop.form] on = true in __form__.toml, then save."),
            ),
            (
                "```\nrm logs/*.log  && echo \"a  b\"\n```",
                "rm logs/*.log && echo",
                Some("rm logs/*.log  && echo \"a  b\""),
            ),
            (
                "See [the `*` row](https://example.com/a_b), [press Save](x).",
                "See the * row",
                Some("See the * row, press Save."),
            ),
            // Done, or dropped.
            ("- [x] Set A to one", "Set A to one", None),
            ("~~Set A to one~~", "Set A to one", None),
        ] {
            let got = quoted(source, quote);
            // Its list comes with it ([`one_quoted_item_brings_its_whole_list`]).
            let mut got = got.iter().map(String::as_str);
            assert_eq!(
                got.find(|g| want.is_none_or(|w| w == *g)),
                want,
                "{source:?} {quote:?}"
            );
        }
        let long = format!("Set A to one, {}.", "and so on ".repeat(60));
        assert!(quoted(&long, "Set A to one").is_empty(), "never cut");
    }

    #[test]
    fn a_step_is_from_what_it_says_it_is_from() {
        let step = |from: &str| TodoStep {
            text: "Plug the reader in".into(),
            from: from.into(),
            ..TodoStep::default()
        };
        let steps = vec![step("issue #9"), step("message"), step("message")];
        let got = grounded(steps, &["Please plug the reader in.".to_owned()], &[]).todo;
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].text, "Please plug the reader in.");
        assert_eq!((got[0].from.as_str(), &got[0].link), ("message", &None));
    }

    /// A value is cut out of the source, never the judge's, and a place is one the texts name.
    #[test]
    fn a_steps_value_is_the_sources_and_a_place_is_named() {
        let own = "In Store console > App content, at https://console.example.com/data, set:\n\n\
                   | Field | Answer |\n|---|---|\n| **Retention** | 30 days |\n\
                   | Contact | `privacy@example.com` |\n| Payment card | waits for the bank |\n\
                   | A | b c | d |\n| Photos | to be decided |\n\n\
                   Then press Save twice.\n\nOn the phone: open the Data form.\n\nNever set these:\n- Sharing on";
        let step = |quote: &str, open: bool| TodoStep {
            text: quote.into(),
            // What a judge would put there itself.
            value: Some("60 days".into()),
            open,
            note: Some("mine".into()),
            from: "message".into(),
            link: None,
        };
        let all = vec![
            step("| Retention | 30 days |", false),
            step("Contact | privacy@example.com", false),
            step("Retention | 60 days", false),
            step("| Payment card | waits for the bank |", true),
            step("press Save twice", false),
            // Something to do is no value to copy, nor is what is not to be set, nor two cells.
            step("open the Data form", false),
            step("Sharing on", false),
            step("A | b c | d", false),
        ];
        let all = grounded(all, &[own.to_owned()], &[]).todo;
        let said: Vec<_> = (all.iter())
            .map(|s| (s.text.as_str(), s.value.as_deref(), s.note.as_deref()))
            .collect();
        let mail = "privacy@example.com";
        assert_eq!(
            said,
            [
                ("Retention: 30 days", Some("30 days"), None),
                ("Contact: privacy@example.com", Some(mail), None),
                (
                    "Not settled yet: Payment card: waits for the bank",
                    None,
                    Some("waits for the bank"),
                ),
                // Brought by the others.
                ("A | b c | d", None, None),
                (
                    "Not settled yet: Photos: to be decided",
                    None,
                    Some("to be decided")
                ),
                ("Then press Save twice.", None, None),
                ("On the phone: open the Data form.", None, None),
                ("Never set these: Sharing on", None, None),
            ]
        );
        let what: Vec<&str> = all.iter().map(|s| s.what()).collect();
        assert_eq!(
            what[..6],
            [
                "Retention",
                "Contact",
                "Payment card",
                "A | b c | d",
                "Photos",
                "Then press Save twice."
            ]
        );
        let at = |label: &str, target: &str| {
            let p = Place {
                label: label.into(),
                target: target.into(),
            };
            place(Some(p), own, &[])
        };
        let there = at(
            "Store console › App content",
            " https://console.example.com/data",
        )
        .unwrap();
        assert_eq!(there.target, "https://console.example.com/data");
        let unseen = at("Store \u{202e}console", "").unwrap();
        assert_eq!(unseen.label, "Store console");
        for elsewhere in [
            "https://evil.example.com",
            "https://console.example.com/dat",
        ] {
            assert_eq!(at("Store console", elsewhere).unwrap().target, "");
        }
        assert_eq!(at("Store console › Data safety", ""), None);
        assert!(knows("Set the 2 values", "Set these 2 values", &[]));
        for own_value in ["Set Retention to 60 days", "Write to me@example.com"] {
            assert!(!knows(own_value, own, &[]), "{own_value}");
        }
    }
    const LINK: &str = "https://github.com/o/shop/issues/163";

    /// What comes of `quotes` out of the issue `source`: the steps, how many are left out, and
    /// whether there may be others.
    fn taken(source: &str, quotes: &[&str]) -> (Vec<String>, u32, bool) {
        let named = [Named {
            title: "issue #163".into(),
            link: LINK.into(),
            text: source.into(),
        }];
        let step = |q: &&str| TodoStep {
            text: (*q).into(),
            from: "issue #163".into(),
            ..TodoStep::default()
        };
        let got = grounded(quotes.iter().map(step).collect(), &[], &named);
        for m in &got.more {
            assert_eq!(
                (m.from.as_str(), m.link.as_deref()),
                ("issue #163", Some(LINK))
            );
        }
        assert!(got.more.len() < 2);
        let more = got.more.first().cloned().unwrap_or_default();
        let todo = got.todo.into_iter().map(|s| s.text).collect();
        (todo, more.left, more.maybe)
    }

    #[test]
    fn one_quoted_item_brings_its_whole_list() {
        for (source, quote, want) in [
            (
                "Fill in the form:\n- Set A to 1 now\n- Set B to 2 now\n- Set C to 3 now\n\nThanks.",
                "Set B to 2 now",
                &["Set A to 1 now", "Set B to 2 now", "Set C to 3 now"][..],
            ),
            // In its order, with what is in an item, over what stands between.
            (
                "1. Open the form. It is slow.\n2. Fill in:\n   - Set A to 1 now\n   - Set B to 2 now\n\
                 Both are safe.\n\n3. Press Save twice\n\n1. Another list",
                "Press Save twice",
                &[
                    "Open the form. It is slow.",
                    "Fill in:",
                    "Set A to 1 now",
                    "Set B to 2 now",
                    "Press Save twice",
                ],
            ),
            (
                "| Field | Answer |\n|---|:--|\n| Retention | 30 days |\n| Sharing | nobody |\n",
                "| Sharing | nobody |",
                &["Retention: 30 days", "Sharing: nobody"],
            ),
            (
                "Run:\n```sh\n# on the laptop\napp sign in\napp update \\\n  --all\n```\n",
                "app sign in",
                &["app sign in", "app update --all"],
            ),
            // What leads a list in brings it.
            (
                "On the mini, run:\n\n1. app sign in\n2. app update\n\nTell me when it is done.",
                "On the mini, run",
                &["On the mini, run:", "app sign in", "app update"],
            ),
            // What is done or dropped is no step any more.
            (
                "- [x] Set A to 1 now\n- [ ] Set B to 2 now\n- ~~Set C to 3 now~~\n- [ ] Set D to 4 now",
                "Set B to 2 now",
                &["Set B to 2 now", "Set D to 4 now"],
            ),
            // Nested in a numbered one, that is the list; bullets in bullets are their own.
            (
                "- The form\n  - Set A to 1 now\n  - Set B to 2 now\n- The cart is slow",
                "Set B to 2 now",
                &["Set A to 1 now", "Set B to 2 now"],
            ),
            // Two lists with a paragraph, or a heading, between them are two.
            (
                "- Set A to 1 now\n\nThat was found:\n\n- The cart is slow",
                "Set A to 1 now",
                &["Set A to 1 now"],
            ),
            (
                "1. Set A to 1 now\n### And\n2. Set B to 2 now\n\n1. Another list",
                "Set A to 1 now",
                &["Set A to 1 now"],
            ),
            // Its own "don't" stays with an item.
            (
                "- Set A to 1 now\n- Do not:\n  - Set B to 2 now\n- Never set C to 3",
                "Set A to 1 now",
                &["Set A to 1 now", "Do not: Set B to 2 now", "Never set C to 3"],
            ),
        ] {
            let (got, left, maybe) = taken(source, &[quote]);
            assert_eq!(got, want, "{source}");
            assert_eq!((left, maybe), (0, source.contains("Another")), "{source}");
            // Quoted twice it is still there once.
            assert_eq!(taken(source, &[quote, quote]).0, want);
        }
    }

    #[test]
    fn what_is_not_shown_is_counted() {
        let long = "and so on ".repeat(40);
        let source = format!("- Set A to 1 now\n- Set B to {long}\n- Set C to 3 now");
        assert_eq!(taken(&source, &["Set A to 1 now"]).1, 1);
        assert_eq!(taken(&source, &["Set A to 1 now"]).0.len(), 2);
        // Refused for a "don't" beside them.
        let source = "Don't do this yet.\n- Set A to 1 now\n- Set B to 2 now";
        let (got, left, _) = taken(source, &["Set B to 2 now"]);
        assert_eq!((got.len(), left), (0, 2), "{got:?}");
        let source = "Set Sharing to Everyone. Don't do this yet. Press Save twice.";
        let (got, left, _) = taken(source, &["Press Save twice", "Set Sharing to Everyone"]);
        assert_eq!((got.len(), left), (0, 2), "{got:?}");
        let old = "Wrong:\n- Set A to 1 now\n- Set B to 2 now";
        assert_eq!(taken(old, &["Set A to 1 now"]), (vec![], 2, false));
        // More than there is room for.
        let many: String = (1..=30).map(|n| format!("{n}. Set box {n} on\n")).collect();
        let (got, left, _) = taken(&many, &["Set box 9 on"]);
        assert_eq!((got.len(), left), (24, 6));
        assert_eq!(got[0], "Set box 1 on");
    }

    #[test]
    fn prose_that_may_say_more_is_never_said_to_be_all() {
        for (source, maybe) in [
            ("Set Retention to 30 days. The form is slow.", false),
            ("Set Retention to 30 days. Then press Save twice.", true),
            (
                "Set Retention to 30 days.\n\nYou also need to sign in there.",
                true,
            ),
            (
                "Set Retention to 30 days.\n\n1. Something\n2. Else here",
                true,
            ),
            ("Set Retention to 30 days.\n\n```\napp update\n```", true),
            ("Set Retention to 30 days.\n[more is left out]", true),
            ("Set Retention to 30 days.\n\nSet Retention to 3", true),
            ("Set Retention to 30 days.\n\n- Sharing: off", true),
            (
                "Set Retention to 30 days. Once it is, I\u{2019}ll mark it ready, merge it, and cut it.",
                false,
            ),
            ("Set Retention to 30 days. Post-quantum signatures are in.", false),
            ("Set Retention to 30 days. When it asks, press Allow.", true),
            ("Set Retention to 30 days. All I need is one command, run in your folder.", true),
            ("Set Retention to 30 days.\n\n`app sync --all`", true),
            // An answer to give here, a remark, and what only leads something in.
            ("Set Retention to 30 days. Tell me when it's done.", false),
            (
                "Set Retention to 30 days. The row is there, clear of the other ones.",
                false,
            ),
            ("In the form, set this:\n\nSet Retention to 30 days.", false),
            (
                "Set Retention to 30 days.\n\n- Signatures: now two (above).",
                false,
            ),
            (
                "Set Retention to 30 days. Tell the shop when it's done.",
                true,
            ),
        ] {
            let (got, left, may) = taken(source, &["Set Retention to 30 days"]);
            assert_eq!((got.len(), left, may), (1, 0, maybe), "{source}");
        }
        // What it quotes isn't there: there is something it means.
        let got = taken("The form is slow.", &["Set Retention to 30 days"]);
        assert_eq!(got, (vec![], 0, true));
        // Nothing quoted: where they may be.
        assert_eq!(taken("1. Set A to 1", &[]), (vec![], 0, true));
        assert_eq!(taken("The form is slow.", &[]), (vec![], 0, false));
        // A change is told as an order: in a text nobody quoted that says nothing.
        let said = |text: &str| {
            let named = [Named {
                title: "issue #163".into(),
                link: LINK.into(),
                text: text.into(),
            }];
            let step = TodoStep {
                text: "Press Save twice".into(),
                from: "message".into(),
                ..TodoStep::default()
            };
            let own = ["#163 is open. Press Save twice.".to_owned()];
            grounded(vec![step], &own, &named).more.len()
        };
        assert_eq!(said("Add the field.\n\nMake the row wider."), 0);
        assert_eq!(said("- [ ] Add the field"), 1);
        assert_eq!(said("You need to add the field."), 1);
        // And a text nobody quoted that has steps.
        let named = [Named {
            title: "issue #163".into(),
            link: LINK.into(),
            text: "1. Set A to 1\n2. Set B to 2".into(),
        }];
        let step = TodoStep {
            text: "Press Save twice".into(),
            from: "message".into(),
            ..TodoStep::default()
        };
        let own = ["Do what #163 says. Press Save twice.".to_owned()];
        let got = grounded(vec![step], &own, &named);
        assert_eq!(got.todo.len(), 1);
        let more: Vec<_> = got
            .more
            .iter()
            .map(|m| (m.from.as_str(), m.left, m.maybe))
            .collect();
        assert_eq!(more, [("message", 0, true), ("issue #163", 0, true)]);
    }

    /// Each message is read by itself: nothing in one says what the next one means.
    #[test]
    fn messages_are_not_read_as_one() {
        let own = [
            "Set A to 1 now.".to_owned(),
            "Don't do this yet.".to_owned(),
        ];
        let step = TodoStep {
            text: "Set A to 1 now".into(),
            from: "message".into(),
            ..TodoStep::default()
        };
        assert_eq!(grounded(vec![step], &own, &[]).todo.len(), 1);
    }

    #[test]
    fn that_it_said_no_steps_is_only_said_where_that_is_known() {
        for (own, none) in [
            ("Is the store's data form updated?", true),
            ("The form still waits. I went on with the cart.", true),
            ("Is it done? Set Retention to 30 days there.", false),
            ("Is it done?\n1. Retention\n2. Sharing", false),
            ("Is it done?\n| Retention | 30 days |", false),
            ("Is it done? You'll have to sign in first.", false),
            ("Is it done? As on https://example.com/form.", false),
            // A command, or something of theirs, however it is told.
            ("Is it done? It gets it ready:\n\n`app sync --all`", false),
            ("Is it done? That is `app sync --all`, by the way.", false),
            ("Is it done? One thing I need from you is a key.", false),
            ("Is it done? The form is on your side.", false),
            ("Is `Retention` right?", true),
            ("Is it as in #163?", false),
            ("Is it as in docs/store.md?", false),
        ] {
            assert_eq!(no_steps(&[own.to_owned()], &[]), none, "{own}");
        }
        let named = |text: &str| {
            [Named {
                title: "issue #163".into(),
                link: LINK.into(),
                text: text.into(),
            }]
        };
        let own = ["Is issue #163 done?".to_owned()];
        assert!(no_steps(&own, &named("The form is slow.")));
        assert!(!no_steps(&own, &named("- [ ] Retention")));
        assert!(!no_steps(
            &own,
            &named("The form is slow.\n[more is left out]")
        ));
    }
}
