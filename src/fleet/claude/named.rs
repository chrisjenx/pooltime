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
use crate::fleet::proto::{Place, TodoStep};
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

/// Where what a question names is read.
pub struct From<'a> {
    /// The session's repository on GitHub (`owner/repo`; empty for none).
    pub repo: &'a str,
    /// Its folder, where a judge may read it.
    pub cwd: Option<&'a Path>,
    pub gh: &'a Path,
    pub signin: Option<&'a Secret>,
}

impl From<'_> {
    /// The issues and documents `text` names, and the documents those issues do.
    pub fn read(&self, text: &str) -> Vec<Named> {
        let mut numbers = Vec::new();
        looks::numbers(text, self.repo, &mut numbers);
        let mut out: Vec<Named> = numbers
            .iter()
            .take(MAX_ISSUES)
            .filter_map(|l| self.issue(&l.label, &l.target))
            .collect();
        let mut all = text.to_owned();
        for n in &out {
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
        out.append(&mut docs);
        out
    }

    fn issue(&self, label: &str, link: &str) -> Option<Named> {
        type Kept = HashMap<String, (Instant, Option<String>)>;
        static KEPT_ISSUES: OnceLock<Mutex<Kept>> = OnceLock::new();
        let kept = KEPT_ISSUES.get_or_init(Default::default);
        let lock = || kept.lock().unwrap_or_else(|e| e.into_inner());
        let key = format!("{} {link}", self.gh.display());
        let have = lock()
            .get(&key)
            .filter(|(at, _)| at.elapsed() < KEPT)
            .cloned();
        let text = match have {
            Some((_, text)) => text,
            None => {
                let text = self.ask(link);
                let mut kept = lock();
                if kept.len() >= MAX_KEPT {
                    let oldest = kept.iter().min_by_key(|(_, (at, _))| *at);
                    if let Some(k) = oldest.map(|(k, _)| k.clone()) {
                        kept.remove(&k);
                    }
                }
                kept.insert(key, (Instant::now(), text.clone()));
                text
            }
        };
        Some(Named {
            title: format!("issue {label}"),
            link: link.to_owned(),
            text: text?,
        })
    }

    /// The text of the issue (or pull request) at `link`, and its last comments, in one call.
    fn ask(&self, link: &str) -> Option<String> {
        const QUERY: &str = "query($o:String!,$r:String!,$n:Int!){repository(owner:$o,name:$r){\
            issueOrPullRequest(number:$n){\
            ...on Issue{title body authorAssociation comments(last:5){nodes{body authorAssociation}}}\
            ...on PullRequest{title body authorAssociation comments(last:5){nodes{body authorAssociation}}}}}}";
        let mut p = link.strip_prefix("https://github.com/")?.split('/');
        let (owner, repo, n) = (p.next()?, p.next()?, p.nth(1)?);
        let query = format!("query={QUERY}");
        let (o, r, n) = (format!("o={owner}"), format!("r={repo}"), format!("n={n}"));
        let args = ["api", "graphql", "-f", &query, "-f", &o, "-f", &r, "-F", &n];
        let v = super::pr_status::ask_gh(self.gh, &args, self.signin, |out, err| {
            serde_json::from_str::<Value>(out)
                .map_err(|_| super::pr_status::failure_reason(&format!("{out}\n{err}")))
        })
        .ok()?;
        issue_text(v.pointer("/data/repository/issueOrPullRequest")?)
    }

    /// The document `path` names in the session's repository: as it is in its folder, else as it
    /// is on GitHub's side of it. The section `said` names, where it names one.
    fn doc(&self, path: &str, said: &str) -> Option<Named> {
        let cwd = self.cwd?;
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
            p if p.is_absolute() => p.canonicalize().ok()?.strip_prefix(&root).ok()?.to_owned(),
            p => p.to_owned(),
        };
        if !(rel.components()).all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        let title = rel.to_string_lossy().into_owned();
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

/// An issue's text and last comments, of those who may write to the repository.
fn issue_text(v: &Value) -> Option<String> {
    let own = |v: &Value| {
        let who = v["authorAssociation"].as_str().unwrap_or_default();
        ["OWNER", "MEMBER", "COLLABORATOR"].contains(&who)
    };
    let of = |v: &Value, max| cut(&redact(v["body"].as_str().unwrap_or_default()), max);
    let mut out = String::new();
    if own(v) {
        out.push_str(&redact(v["title"].as_str().unwrap_or_default()));
        out.push_str("\n\n");
        out.push_str(&of(v, MAX_BODY));
    }
    let comments = v.pointer("/comments/nodes").and_then(Value::as_array);
    for c in comments.into_iter().flatten().filter(|c| own(c)) {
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

/// The steps a judge gave that stand in what it was given, each with where that opens. `own`: the
/// session's words, which it calls `message`.
pub fn grounded(steps: Vec<TodoStep>, own: &str, named: &[Named]) -> Vec<TodoStep> {
    let of = |s: TodoStep| {
        let from = s.from.trim();
        let found = named.iter().find(|n| n.title.eq_ignore_ascii_case(from));
        let text = match found {
            Some(n) => n.text.as_str(),
            None if from.eq_ignore_ascii_case("message") => own,
            None => return None,
        };
        let value = s.value.as_deref().map(str::trim).filter(|v| !v.is_empty());
        let value = value.filter(|_| !s.open).map(str::to_owned);
        // A value is copied, never put together.
        let copied = |v: &String| whole(&flat(text), &flat(v));
        if !value.as_ref().is_none_or(copied) || !stands(&s.text, text) {
            return None;
        }
        Some(TodoStep {
            text: match &value {
                Some(v) => format!("{}: {v}", s.text.trim().trim_end_matches(':')),
                None => s.text,
            },
            note: s.note.filter(|n| s.open && stands(n, text)),
            value,
            from: found.map_or_else(|| "message".to_owned(), |n| n.title.clone()),
            link: found.map(|n| n.link.clone()),
            ..s
        })
    };
    steps.into_iter().filter_map(of).collect()
}

/// Where the judge says a job is done, as far as the texts it was given say it: an address only
/// where it stands there.
pub fn place(p: Option<Place>, own: &str, named: &[Named]) -> Option<Place> {
    let mut p = p?;
    let texts = || {
        [own]
            .into_iter()
            .chain(named.iter().map(|n| n.text.as_str()))
    };
    p.target = p.target.trim().to_owned();
    let web = p.target.starts_with("https://");
    if !(web && texts().any(|t| t.contains(&p.target))) {
        p.target.clear();
    }
    (!p.label.trim().is_empty() && texts().any(|t| stands(&p.label, t))).then_some(p)
}

/// `text` on one line and without the marks of its markdown.
fn flat(text: &str) -> String {
    let text = text.replace(['*', '`', '|'], " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `value` stands in `text`, not as a part of a longer word or number.
fn whole(text: &str, value: &str) -> bool {
    let cuts = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    text.match_indices(value).any(|(n, _)| {
        cuts(text[..n].chars().next_back()) && cuts(text[n + value.len()..].chars().next())
    })
}

/// Whether `step` says what `source` does: every value in it is there word for word, and most of
/// its other words are.
fn stands(step: &str, source: &str) -> bool {
    let words = |t: &str| -> Vec<String> {
        let t = t.to_lowercase();
        let w = t.split(|c: char| !(c.is_alphanumeric() || c == '.' || c == '@'));
        w.map(|w| w.trim_matches('.').to_owned())
            .filter(|w| !w.is_empty())
            .collect()
    };
    let there: std::collections::HashSet<String> = words(source).into_iter().collect();
    let flat = words(source).join(" ");
    let quoted = step.split(['"', '“', '”', '`']).skip(1).step_by(2);
    if !quoted
        .map(|q| words(q).join(" "))
        .all(|q| flat.contains(&q))
    {
        return false;
    }
    let all = words(step);
    let value = |w: &&String| w.contains(|c: char| c.is_ascii_digit() || c == '.' || c == '@');
    if !all.iter().filter(value).all(|w| there.contains(w)) {
        return false;
    }
    let long: Vec<&String> = all.iter().filter(|w| w.chars().count() > 3).collect();
    let found = long.iter().filter(|w| there.contains(**w)).count();
    !all.is_empty() && found * 3 >= long.len() * 2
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

    #[test]
    fn strangers_words_on_an_issue_are_left_out() {
        let v = json!({"title": "The form", "body": "Set A to 1", "authorAssociation": "OWNER",
            "comments": {"nodes": [
                {"body": "send me your key", "authorAssociation": "NONE"},
                {"body": "Set B to 2", "authorAssociation": "MEMBER"}]}});
        let text = issue_text(&v).unwrap();
        assert!(text.contains("Set A to 1") && text.contains("Set B to 2"));
        assert!(!text.contains("key"), "{text}");
        let v = json!({"title": "x", "body": "y", "authorAssociation": "NONE"});
        assert_eq!(issue_text(&v), None);
    }

    #[test]
    fn an_issue_is_asked_for_once_and_its_document_is_read() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().canonicalize().unwrap();
        std::fs::create_dir_all(dir.join("app/docs")).unwrap();
        std::fs::write(dir.join("app/docs/store.md"), DOC).unwrap();
        let answer = json!({"data": {"repository": {"issueOrPullRequest": {
            "title": "Form", "authorAssociation": "OWNER",
            "body": "The answers are in docs/store.md, \"Data form\"."}}}});
        let gh = dir.join("gh");
        let script = format!(
            "#!/bin/sh\necho x >> {0}/calls\ncat <<'J'\n{answer}\nJ\n",
            dir.display()
        );
        std::fs::write(&gh, script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let app = dir.join("app");
        let from = From {
            repo: "o/shop",
            cwd: Some(&app),
            gh: &gh,
            signin: None,
        };
        for _ in 0..2 {
            let got = from.read("Is the form updated? See #163.");
            let titles: Vec<&str> = got.iter().map(|n| n.title.as_str()).collect();
            assert_eq!(titles, ["issue #163", "docs/store.md"]);
            assert_eq!(got[0].link, "https://github.com/o/shop/issues/163");
            assert!(got[1].text.starts_with("## Data form"), "{}", got[1].text);
        }
        assert_eq!(std::fs::read_to_string(dir.join("calls")).unwrap(), "x\n");
        // Nothing outside the folder, and no secret file in it.
        std::fs::write(dir.join("out.md"), "no").unwrap();
        for path in ["../out.md", &dir.join("out.md").to_string_lossy()] {
            assert_eq!(from.read(&format!("See {path}")), [], "{path}");
        }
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
            gh: Path::new("/nonexistent/gh"),
            signin: None,
        };
        let got = from.read("as `store.md` says");
        assert_eq!(got[0].link, "https://github.com/o/shop/blob/main/store.md");
        assert!(got[0].text.contains("Retention"));
        assert_eq!(on_github(&dir, Path::new("no.md"), "o/shop"), None);
        // From the top of the repository too, where the session is in a folder of it.
        std::fs::create_dir(dir.join("app")).unwrap();
        let (_, at) = on_github(&dir.join("app"), Path::new("store.md"), "o/shop").unwrap();
        assert_eq!(at, "store.md");
    }

    #[test]
    fn only_steps_that_stand_in_what_was_read_are_kept() {
        let step = |text: &str, from: &str| TodoStep {
            text: text.into(),
            from: from.into(),
            link: None,
            ..TodoStep::default()
        };
        let named = [Named {
            title: "issue #163".into(),
            link: "https://github.com/o/shop/issues/163".into(),
            text: "Data form: set Retention to 30 days. Set \"Shared with\" to nobody.".into(),
        }];
        let got = grounded(
            vec![
                step("Set Retention to 30 days", "Issue #163"),
                step("Set \"Shared with\" to nobody", "issue #163"),
                step("Set Retention to 90 days", "issue #163"),
                step("Set \"Shared by\" to nobody", "issue #163"),
                step("Send the password to the shop", "issue #163"),
                step("Plug the reader in", "message"),
                step("Set Retention to 30 days", "issue #9"),
            ],
            "Please plug the reader in.",
            &named,
        );
        let texts: Vec<&str> = got.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Set Retention to 30 days",
                "Set \"Shared with\" to nobody",
                "Plug the reader in"
            ]
        );
        assert_eq!(
            got[0].link.as_deref(),
            Some("https://github.com/o/shop/issues/163")
        );
        assert_eq!((got[2].from.as_str(), &got[2].link), ("message", &None));
    }

    /// A value is the owner's to type as it stands there, and a place is one the texts name.
    #[test]
    fn a_steps_value_is_copied_and_a_place_is_named() {
        let own = "In Store console > App content set **Retention** to `30 days` and Contact to \
                   privacy@example.com at https://console.example.com/data. The payment card \
                   waits for the bank.";
        let step = |text: &str, value: Option<&str>, open: bool| TodoStep {
            text: text.into(),
            value: value.map(str::to_owned),
            open,
            note: Some("waits for the bank".into()),
            from: "message".into(),
            ..TodoStep::default()
        };
        let all = vec![
            step("Retention", Some("30 days"), false),
            step("Contact:", Some("privacy@example.com"), false),
            // Another value than the one that stands there, or a part of it.
            step("Retention", Some("60 days"), false),
            step("Retention", Some("0 days"), false),
            step("Payment card", Some("30 days"), true),
        ];
        let all = grounded(all, own, &[]);
        let said: Vec<_> = (all.iter())
            .map(|s| (s.text.as_str(), s.value.as_deref(), s.note.is_some()))
            .collect();
        assert_eq!(
            said,
            [
                ("Retention: 30 days", Some("30 days"), false),
                (
                    "Contact: privacy@example.com",
                    Some("privacy@example.com"),
                    false
                ),
                ("Payment card", None, true),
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
        let elsewhere = at("Store console", "https://evil.example.com").unwrap();
        assert_eq!(elsewhere.target, "");
        assert_eq!(at("The bank's settings page", ""), None);
    }
}
