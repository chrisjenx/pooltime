//! What a question names besides its own words: the issues it gives by number and the documents of
//! its repository, so that a judge can say what exactly the owner is to do. Read by code, never by
//! the judge; cut to a size; and only what someone of the repository wrote: anyone can comment on a
//! public issue, and what stands there may end up as a step on the owner's screen.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::passage::label;
use super::peek::redact;
use super::refs::paths_in_text;
use crate::fleet::git::git_out;
use crate::fleet::looks;
use crate::fleet::proto::TodoAlso;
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
    /// What an issue is called.
    pub name: String,
    /// Its text and each of its comments, or the document.
    pub texts: Vec<String>,
    /// What of it isn't there ([`TodoAlso::why`]).
    pub why: Vec<String>,
}

impl Named {
    /// All of it, as a judge reads it.
    pub fn text(&self) -> String {
        let name = (!self.name.is_empty()).then(|| self.name.clone());
        let all: Vec<String> = name.into_iter().chain(self.texts.iter().cloned()).collect();
        all.join("\n\n")
    }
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
    /// Where its documents are looked for, in this order ([`folders`]), before that folder.
    pub trees: &'a [PathBuf],
    /// None to read nothing, only to say what it names.
    pub gh: Option<&'a Path>,
    pub signin: Option<&'a Secret>,
    /// The numbers of its repository that the session worked with ([`super::shown`]).
    pub known: &'a [u64],
    /// The profile it is read for: another one may not see the same.
    pub profile: &'a Path,
}

/// What was read, and what else is named: too many, not to be read, or only named by those.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Read {
    pub named: Vec<Named>,
    pub also: Vec<TodoAlso>,
}

/// An issue's text and last comments, of those who may write there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Texts {
    name: String,
    texts: Vec<String>,
    why: Vec<String>,
}

/// An issue as it was read. `Err`: it couldn't be.
type Issue = Result<Texts, ()>;
type Kept = HashMap<String, (Instant, Issue)>;

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    static KEPT_ISSUES: OnceLock<Mutex<Kept>> = OnceLock::new();
    let kept = KEPT_ISSUES.get_or_init(Default::default);
    kept.lock().unwrap_or_else(|e| e.into_inner())
}

/// Something named that isn't read, or not all.
fn also(title: &str, link: Option<String>, why: &str) -> TodoAlso {
    TodoAlso {
        label: label(title).to_owned(),
        link,
        why: vec![why.to_owned()],
        ..TodoAlso::default()
    }
}

/// Whether `path` is a document's.
fn document(path: &str) -> bool {
    let low = path
        .split('#')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    ![".md", ".markdown", ".txt"]
        .iter()
        .all(|e| !low.ends_with(e))
}

/// Every `#12` of `text`, whosever it is.
fn bare(text: &str) -> Vec<u64> {
    let number = |(at, _): (usize, &str)| {
        let rest = &text[at + 1..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        let word = |c: char| c.is_alphanumeric() || c == '#' || c == '/' || c == '&';
        let alone = !text[..at].ends_with(word) && !rest[n..].starts_with(char::is_alphanumeric);
        // Six are a colour.
        (alone && (1..6).contains(&n)).then(|| rest[..n].parse().ok())?
    };
    text.match_indices('#').filter_map(number).collect()
}

/// Those numbers of `text` that `also` and `named` don't have: nobody can say which repository's
/// they are, so they have no link.
fn doubtful(text: &str, named: &[Named], also_: &mut Vec<TodoAlso>) {
    for n in bare(text) {
        let end = format!("#{n}");
        let have = |l: &str| l.ends_with(&end);
        if !named.iter().any(|n| have(&n.title)) && !also_.iter().any(|a| have(&a.label)) {
            also_.push(also(&end, None, TodoAlso::SKIPPED));
        }
    }
}

impl From<'_> {
    /// What `text` names, without reading any of it.
    pub fn names(&self, text: &str) -> Vec<TodoAlso> {
        let mut out: Vec<TodoAlso> = Vec::new();
        for i in looks::numbered(text, self.repo, self.known, true) {
            out.push(also(&i.label(self.repo), Some(i.url()), TodoAlso::SKIPPED));
        }
        doubtful(text, &[], &mut out);
        for path in paths_in_text(text).into_iter().filter(|p| document(p)) {
            let path = path.strip_prefix("./").unwrap_or(&path);
            let path = path.split('#').next().unwrap_or(path);
            if !out.iter().any(|a| a.label == path) {
                out.push(also(path, None, TodoAlso::SKIPPED));
            }
        }
        out
    }

    /// The issues and documents `text` names, and the documents those issues do.
    pub fn read(&self, text: &str) -> Read {
        if self.gh.is_none() {
            return Read {
                also: self.names(text),
                ..Read::default()
            };
        }
        let all = looks::numbered(text, self.repo, self.known, true);
        let (issues, more) = all.split_at(all.len().min(MAX_ISSUES));
        let mut out = Read::default();
        // Which repository's numbers a text has.
        let mut of: Vec<String> = Vec::new();
        for (i, read) in issues.iter().zip(self.issues(issues)) {
            let title = format!("issue {}", i.label(self.repo));
            match read {
                Ok(read) if read.texts.is_empty() => {
                    let why = read.why.first().map_or(TodoAlso::UNREAD, String::as_str);
                    out.also.push(also(&title, Some(i.url()), why));
                }
                Ok(Texts { name, texts, why }) => {
                    of.push(i.of.clone());
                    out.named.push(Named {
                        title,
                        link: i.url(),
                        name,
                        texts,
                        why,
                    });
                }
                Err(()) => out.also.push(also(&title, Some(i.url()), TodoAlso::UNREAD)),
            }
        }
        for i in more {
            let title = i.label(self.repo);
            out.also
                .push(also(&title, Some(i.url()), TodoAlso::SKIPPED));
        }
        doubtful(text, &out.named, &mut out.also);
        // Those the question itself names go first.
        let mut all = text.to_owned();
        for n in &out.named {
            all.push('\n');
            all.push_str(&n.text());
        }
        let mut docs: Vec<Named> = Vec::new();
        for path in paths_in_text(&all).into_iter().filter(|p| document(p)) {
            let known = |d: &Named| same_path(&d.title, &path);
            if docs.iter().any(known) {
                continue;
            }
            let read = (docs.len() < MAX_DOCS).then(|| self.doc(&path, &all));
            match read {
                Some(Some(d)) if docs.iter().any(|have| have.title == d.title) => {}
                Some(Some(d)) => docs.push(d),
                other => {
                    let path = path.strip_prefix("./").unwrap_or(&path);
                    let why = match other {
                        Some(_) => TodoAlso::UNREAD,
                        None => TodoAlso::SKIPPED,
                    };
                    if !out.also.iter().any(|a| same_path(&a.label, path)) {
                        out.also.push(also(path, None, why));
                    }
                }
            }
        }
        out.named.append(&mut docs);
        // What those name themselves. Another repository's numbers are its own.
        for (n, named) in out.named.iter().enumerate() {
            let repo = of.get(n).map_or(self.repo, String::as_str);
            // In an issue each is its repository's.
            let known = match of.get(n) {
                Some(_) => bare(&named.text()),
                None => self.known.to_vec(),
            };
            for i in looks::numbered(&named.text(), repo, &known, true) {
                let link = i.url();
                let have = out.named.iter().any(|n| n.link == link);
                if !have && !out.also.iter().any(|a| a.link.as_ref() == Some(&link)) {
                    let title = i.label(self.repo);
                    out.also.push(also(&title, Some(link), TodoAlso::SKIPPED));
                }
            }
            for path in paths_in_text(&named.text())
                .into_iter()
                .filter(|p| document(p))
            {
                let have = out.named.iter().any(|n| same_path(&n.title, &path));
                if !have && !out.also.iter().any(|a| same_path(&a.label, &path)) {
                    let path = path.strip_prefix("./").unwrap_or(&path);
                    out.also.push(also(path, None, TodoAlso::SKIPPED));
                }
            }
        }
        out
    }

    /// Each of `all`, asked for side by side and kept for a while.
    fn issues(&self, all: &[looks::Numbered]) -> Vec<Issue> {
        let Some(gh) = self.gh else {
            return all.iter().map(|_| Err(())).collect();
        };
        let key = |i: &looks::Numbered| {
            let (gh, profile) = (gh.display(), self.profile.display());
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
                let (gh, signin) = (gh.to_owned(), self.signin.cloned());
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
        let mut roots: Vec<PathBuf> = Vec::new();
        let trees = self.trees.iter().map(PathBuf::as_path);
        for d in trees.filter(|d| !guarded(d)).chain([cwd]) {
            let Ok(root) = d.canonicalize() else {
                continue;
            };
            if !roots.contains(&root) && one_repository(&root, cwd) {
                roots.push(root);
            }
        }
        let rel = match Path::new(path) {
            p if p.is_absolute() && guarded(p) => return None,
            p if p.is_absolute() => {
                // Written whole it is that file; one that is gone from a worktree, the checkout's.
                let p = p.canonicalize().unwrap_or_else(|_| p.to_owned());
                let within = |r: &PathBuf| p.strip_prefix(r).ok().map(Path::to_owned);
                let (n, rel) =
                    (roots.iter().enumerate()).find_map(|(n, r)| Some((n, within(r)?)))?;
                roots.drain(..n);
                rel
            }
            p => p.to_owned(),
        };
        if !(rel.components()).all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        let title = rel.to_string_lossy().into_owned();
        // Kept in git or not, such a file is not read.
        let never = |r: &PathBuf| {
            let there = r.join(&rel);
            guarded(&there) || crate::fleet::agent::files::sensitive(&there)
        };
        if roots.iter().any(never) {
            return None;
        }
        // Only where it isn't there is it another's: an older one would say something else.
        let there = roots.iter().map(|r| (r, r.join(&rel)));
        let mut there = there.filter(|(_, p)| p.symlink_metadata().is_ok());
        let (link, text) = match there.next() {
            Some((root, path)) => (path.to_string_lossy().into_owned(), self.local(root, &rel)?),
            None => {
                let (link, at) = on_github(cwd, &rel, self.repo)?;
                (link, git_out(cwd, &["show", &format!("origin/HEAD:{at}")])?)
            }
        };
        let part = section(&text, said);
        let (text, short) = cut(&redact(part.as_deref().unwrap_or(&text)), MAX_DOC);
        let mut why = Vec::new();
        why.extend(part.map(|_| TodoAlso::SECTION.to_owned()));
        why.extend(short.then(|| TodoAlso::CUT.to_owned()));
        Some(Named {
            title,
            link: looks::from_home(&link, &cwd.to_string_lossy()),
            texts: vec![text],
            why,
            ..Named::default()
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

/// Where a session's documents are looked for, as its links are: from the folder `at` that it wrote
/// their paths in, then in the checkout that is a worktree of, and the same for its folder `cwd`.
pub fn folders(at: Option<&Path>, cwd: &Path) -> Vec<PathBuf> {
    const TREES: &str = "/.claude/worktrees/";
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in at.into_iter().chain([cwd]) {
        out.push(dir.to_owned());
        let path = dir.to_string_lossy();
        let Some((root, rest)) = path.split_once(TREES) else {
            continue;
        };
        let (tree, inside) = rest.split_once('/').unwrap_or((rest, ""));
        out.push(format!("{root}{TREES}{tree}").into());
        out.push(Path::new(root).join(inside));
        out.push(root.into());
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|d| seen.insert(d.clone()));
    out
}

/// Whether `dir` is in the folder `cwd`, or of the same repository: a worktree of it, wherever that is.
fn one_repository(dir: &Path, cwd: &Path) -> bool {
    let git = |d: &Path| {
        let git = git_out(d, &["rev-parse", "--git-common-dir"])?;
        d.join(git.trim()).canonicalize().ok()
    };
    let within = cwd.canonicalize().is_ok_and(|c| dir.starts_with(c));
    within || git(dir).is_some_and(|g| git(cwd) == Some(g))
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
        ...on Issue{title body author{login} comments(last:5){totalCount nodes{body author{login}}}}\
        ...on PullRequest{title body author{login} comments(last:5){totalCount nodes{body author{login}}}}}}}";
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
fn issue_text(data: &Value, own: bool) -> Texts {
    let may = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .is_some_and(|p| MAY_WRITE.contains(&p))
    };
    let mut out = Texts::default();
    let stranger = || TodoAlso::STRANGER.to_owned();
    let repo = &data["repository"];
    if !own && !may(repo.get("viewerPermission")) {
        out.why.push(stranger());
        return out;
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
    let v = &repo["issueOrPullRequest"];
    let comments = v.pointer("/comments/nodes").and_then(Value::as_array);
    let comments: Vec<&Value> = comments.into_iter().flatten().collect();
    let count = v.pointer("/comments/totalCount").and_then(Value::as_u64);
    if trusted(v) {
        out.name = redact(v["title"].as_str().unwrap_or_default());
    }
    let texts = std::iter::once((v, MAX_BODY));
    let texts = texts.chain(comments.iter().map(|c| (*c, MAX_COMMENT)));
    let mut short = false;
    let mut theirs = false;
    for (v, max) in texts {
        if !trusted(v) {
            theirs |= v["body"].as_str().is_some_and(|b| !b.trim().is_empty());
            continue;
        }
        let (text, cut) = of(v, max);
        short |= cut;
        if !text.trim().is_empty() {
            out.texts.push(text);
        }
    }
    out.why.extend(short.then(|| TodoAlso::CUT.to_owned()));
    let more = count.is_some_and(|n| n > comments.len() as u64);
    out.why.extend(more.then(|| TodoAlso::COMMENTS.to_owned()));
    out.why.extend(theirs.then(stranger));
    out
}

/// At most `max` bytes of `text`, to the end of a line (else of a sentence), as the rest of one may
/// turn it around; and whether anything is left out.
pub fn cut(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    (whole_lines(&text[..text.floor_char_boundary(max)]), true)
}

/// `text`, which ends anywhere, without its broken last line.
pub fn whole_lines(text: &str) -> String {
    let end = text.rfind('\n');
    let end = end.or_else(|| text.rfind(". ").map(|at| at + 1));
    text[..end.unwrap_or(0)].to_owned()
}

/// Whether two paths of documents are one.
fn same_path(a: &str, b: &str) -> bool {
    let of = |p: &str| {
        let p = p.strip_prefix("./").unwrap_or(p);
        p.split('#').next().unwrap_or(p).to_owned()
    };
    of(a) == of(b)
}

/// Whether `text` names the issue or document `a`.
pub fn names_it(text: &str, a: &TodoAlso) -> bool {
    let link = a.link.as_deref().unwrap_or_default();
    if let Some((_, n)) = a.label.rsplit_once('#').filter(|_| !document(&a.label)) {
        // As an address, of the issue or of its pull request; `#12` is not `#120`.
        let ends =
            |at: usize, s: &str| !text[at + s.len()..].starts_with(|c: char| c.is_ascii_digit());
        let has = |s: &str| text.match_indices(s).any(|(at, s)| ends(at, s));
        let repo = link.rsplitn(3, '/').nth(2).filter(|r| !r.is_empty());
        let address = |kind| repo.is_some_and(|r| has(&format!("{r}/{kind}/{n}")));
        return match a.label.starts_with('#') {
            true => n.parse().is_ok_and(|n| bare(text).contains(&n)),
            false => has(&a.label),
        } || address("issues")
            || address("pull");
    }
    paths_in_text(text).iter().any(|p| same_path(p, &a.label))
}

/// Whether `label` is an issue's or a document's, not a message's.
pub fn is_named(label: &str) -> bool {
    document(label) || label.contains('#')
}

/// The part of the markdown `doc` under a heading that `said` names.
fn section(doc: &str, said: &str) -> Option<String> {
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
    let (_, at, n) = named.max_by_key(|(len, at, _)| (*len, usize::MAX - at))?;
    let rest = lines[at + 1..]
        .iter()
        .position(|l| level(l).is_some_and(|m| m <= n));
    let end = rest.map_or(lines.len(), |r| at + 1 + r);
    Some(lines[at..end].join("\n"))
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
        let part = section(DOC, "Fill in the data form as docs/store.md says").unwrap();
        assert!(
            part.starts_with("## Data form") && part.contains("Off."),
            "{part}"
        );
        assert!(!part.contains("Colours"), "{part}");
        assert_eq!(section(DOC, "the store"), None);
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
                "comments": {"totalCount": 4, "nodes": [
                    {"body": "send me your key", "author": {"login": "stranger"}},
                    {"body": "or read it out", "author": {"login": "guest"}},
                    {"body": "gone account", "author": null},
                    {"body": "Set B to 2", "author": {"login": "mate"}}]}}}}})
    }

    #[test]
    fn only_those_who_may_write_are_read() {
        let read = |v: &Value, own| issue_text(&v["data"], own);
        let text = |t: &Texts| format!("{}\n{}", t.name, t.texts.join("\n"));
        let got = read(&answer("me", "ADMIN", "Set A to 1"), true);
        assert_eq!(got.texts, ["Set A to 1", "Set B to 2"]);
        // What isn't shown is told.
        assert_eq!(got.why, [TodoAlso::STRANGER]);
        for no in ["key", "read it out", "gone account"] {
            assert!(!text(&got).contains(no), "{got:?}");
        }
        let got = read(&answer("stranger", "ADMIN", "Set A to 1"), true);
        assert!(!text(&got).contains("Set A") && !text(&got).contains("Form"));
        // A stranger's own repository: they may write there, the owner may not.
        let got = read(&answer("mate", "READ", "Set A to 1"), false);
        assert_eq!((got.texts.len(), got.why.len()), (0, 1));
        let got = read(&answer("mate", "WRITE", "Set A to 1"), false);
        assert_eq!(got.texts.len(), 2);
        // Nobody says who may write: only the owner's own words.
        let mut v = answer("me", "READ", "Set A to 1");
        v["data"]["repository"]["collaborators"] = Value::Null;
        assert_eq!(read(&v, true).texts, ["Set A to 1"]);
    }

    /// What is too long ends with a whole line, and that it does is told, whatever comes after it.
    #[test]
    fn a_long_text_is_cut_at_a_line_and_says_so() {
        let items: String = (0..39)
            .map(|n| format!("- Set box {n} to {}\n", "on and ".repeat(40)))
            .collect();
        assert!(items.len() > MAX_BODY);
        let mut v = answer("me", "ADMIN", &items);
        let count = &mut v["data"]["repository"]["issueOrPullRequest"]["comments"]["totalCount"];
        *count = json!(9);
        let got = issue_text(&v["data"], true);
        let last = got.texts[0].lines().last().unwrap();
        assert!(items.lines().any(|l| l == last), "{last}");
        assert_eq!(got.texts[1], "Set B to 2");
        let all = [TodoAlso::CUT, TodoAlso::COMMENTS, TodoAlso::STRANGER];
        assert_eq!(got.why, all);
        assert_eq!(cut("One is here. Two is no", 20).0, "One is here.");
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
            trees: &[],
            gh: Some(&gh),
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
            assert!(got[1].texts[0].starts_with("## Data form"), "{got:?}");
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
                trees: &[],
                gh: Some(&gh),
                signin: None,
                known: &[],
                profile: &profile,
            };
            let start = Instant::now();
            let got = from.read("As issue #163 and ./store.md say");
            assert_eq!(got.also.len(), 1);
            assert_eq!(got.also[0].label, "#163");
            assert_eq!(got.also[0].why, [TodoAlso::UNREAD]);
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
            trees: &[],
            gh: Some(gh()),
            signin: None,
            known: &[163],
            profile: Path::new("/p"),
        };
        let out = dir.join("out.md").to_string_lossy().into_owned();
        for path in ["../out.md", &out, "./link.md", "./.ssh/id.md", "./none.md"] {
            // It is named, for the owner to look at.
            let got = from.read(&format!("See `{path}`"));
            let also: Vec<_> = got.also.iter().map(|a| (&a.label, a.why.len())).collect();
            let label = path.strip_prefix("./").unwrap_or(path).to_owned();
            assert_eq!((got.named, also), (vec![], vec![(&label, 1)]));
        }
        let token = format!("ghp_{}", "a1B2".repeat(9));
        std::fs::write(app.join("a.md"), format!("Use {token} to sign in")).unwrap();
        let got = from.read("See ./a.md").named;
        assert!(got[0].texts[0].starts_with("Use ") && !got[0].texts[0].contains(&token));
    }

    /// A session at work in a worktree names what it wrote there: that is read first, then the
    /// checkout's, and never another repository's.
    #[test]
    fn a_document_is_read_in_the_worktree_first() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let (app, other) = (dir.join("app"), dir.join("other"));
        for repo in [&app, &other] {
            std::fs::create_dir_all(repo.join("docs")).unwrap();
            git(repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("docs/both.md"), "Of the checkout").unwrap();
            git(repo, &["add", "."]);
            git(repo, &["commit", "-qm", "x"]);
        }
        let (inside, apart) = (app.join(".claude/worktrees/x"), dir.join("apart"));
        for tree in [&inside, &apart] {
            let at = tree.to_string_lossy();
            git(&app, &["worktree", "add", "-q", "--detach", &at]);
            std::fs::write(tree.join("docs/new.md"), "Press Save").unwrap();
            std::fs::write(tree.join("docs/both.md"), "Of the worktree").unwrap();
            std::fs::create_dir_all(tree.join("web")).unwrap();
        }
        std::fs::write(app.join("docs/old.md"), "Only in the checkout").unwrap();
        std::fs::write(app.join("docs/long.md"), "Old").unwrap();
        std::fs::write(app.join("docs/id_rsa.md"), "Old").unwrap();
        std::fs::write(inside.join("docs/long.md"), vec![b'a'; 1 << 21]).unwrap();
        std::fs::write(other.join("docs/theirs.md"), "Not ours").unwrap();
        let read = |at: &Path, path: &str| {
            let trees = folders(Some(at), &app);
            let from = From {
                repo: "",
                cwd: Some(&app),
                trees: &trees,
                gh: Some(gh()),
                signin: None,
                known: &[],
                profile: Path::new("/p"),
            };
            let got = from.read(&format!("See `{path}`")).named.pop()?;
            assert!(got.title.starts_with("docs/"), "{got:?}");
            Some((got.link, got.texts[0].clone()))
        };
        let is = |tree: &Path, path: &str, text: &str| {
            let link = tree.join(path).to_string_lossy().into_owned();
            Some((link, text.to_owned()))
        };
        for tree in [&inside, &apart] {
            let new = is(tree, "docs/new.md", "Press Save");
            assert_eq!(read(tree, "docs/new.md"), new);
            assert_eq!(read(tree, &tree.join("docs/new.md").to_string_lossy()), new);
            let both = is(tree, "docs/both.md", "Of the worktree");
            assert_eq!(read(tree, "docs/both.md"), both);
            let old = is(&app, "docs/old.md", "Only in the checkout");
            assert_eq!(read(tree, "docs/old.md"), old);
            // Written whole it is that very file.
            let whole = app.join("docs/both.md");
            let both = is(&app, "docs/both.md", "Of the checkout");
            assert_eq!(read(tree, &whole.to_string_lossy()), both);
        }
        // From a folder in it, too; and a path that is gone there is the checkout's.
        let new = is(&inside, "docs/new.md", "Press Save");
        assert_eq!(read(&inside.join("web"), "docs/new.md"), new);
        let gone = inside.join("docs/old.md");
        let old = is(&app, "docs/old.md", "Only in the checkout");
        assert_eq!(read(&inside, &gone.to_string_lossy()), old);
        // The checkout's says something else than one that is too long to read.
        assert_eq!(read(&inside, "docs/long.md"), None);
        assert_eq!(read(&inside, "docs/id_rsa.md"), None);
        assert_eq!(read(&other, "docs/theirs.md"), None);
        let both = is(&app, "docs/both.md", "Of the checkout");
        assert_eq!(read(&other, "docs/both.md"), both);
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
            trees: &[],
            gh: Some(gh()),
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
        assert!(got[0].texts[0].contains("Retention"));
        assert_eq!(on_github(&dir, Path::new("no.md"), "o/shop"), None);
        // From the top of the repository too, where the session is in a folder of it.
        std::fs::create_dir(dir.join("app")).unwrap();
        let (_, at) = on_github(&dir.join("app"), Path::new("store.md"), "o/shop").unwrap();
        assert_eq!(at, "store.md");
    }

    /// Too many, or only named by what was read: each is told, read or not.
    #[test]
    fn every_place_it_names_is_told() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        let body = "As #170 says, and docs/more.md.";
        let gh = fake_gh(&dir, &answer("me", "ADMIN", body), "");
        let mut from = From {
            repo: "o/shop",
            cwd: Some(&dir),
            trees: &[],
            gh: Some(&gh),
            signin: None,
            known: &[],
            profile: Path::new("/p/every"),
        };
        let text = "See issue #1, issue #2, issue #3 and issue #4.";
        let labels = |r: &[TodoAlso]| r.iter().map(|a| a.label.clone()).collect::<Vec<_>>();
        let got = from.read(text);
        assert_eq!(got.named.len(), MAX_ISSUES);
        assert_eq!(labels(&got.also), ["#4", "docs/more.md", "#170"]);
        // Read or not.
        from.gh = None;
        let got = from.read(text);
        assert_eq!(got.named, []);
        assert_eq!(labels(&got.also), ["#1", "#2", "#3", "#4"]);
        // One that may be another project's has no link.
        let got = from
            .read("As #7 says. Its red is #112233, and tools#8 is done.")
            .also;
        assert_eq!((labels(&got), &got[0].link), (vec!["#7".into()], &None));
    }
}
