//! The owner's standing rules, one markdown file per profile (`<dir>/rules/<profile>.md`), plus
//! the hard limits that live in code. Each profile is its own tenant: the personal starting rules
//! seed only the pooled profile's file, any other profile starts with the always-ask list alone.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fs;
use std::ops::Range;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use serde::Serialize;

use crate::config::ProfilePolicy;
use crate::fleet::grounds;
use crate::fsutil::{atomic_write, guarded_patch, Patch, WriteOutcome};

/// Starting rules for the pooled profile.
pub const SEED: &str = "\
## Never ask
- pooltime releases.
- Push commits that have been reviewed.
- Re-arm CI and merge-queue watches.
- Small follow-ups.
- Split big tickets into chunks.
- Fix flaky or pre-existing failures.
- Upgrade my dev machines after a release.
- Don't re-confirm standing rules.

## Always ask
- Money.
- Going public outside pre-approved channels.
- Contacting people (draft only).
- New direction, scope or visual taste (show the options side by side).
- Secrets, keys, production config, force pushes, deleting others' branches or data.
- Physical or console steps.

## Repos others share
- Open PRs and answer reviews.
- Merge or contact people only where I already do that kind of thing there; scoped rules per repo or org decide.

## Per project
Rules for one project go under a `### owner/repo` heading and apply only to that project.
";

/// Starting rules for every other profile: nothing personal is assumed.
pub const TENANT_SEED: &str = "\
## Never ask
This profile starts with nothing assumed. Add rules here as you decide them.

## Always ask
- Money.
- Going public outside pre-approved channels.
- Contacting people (draft only).
- New direction, scope or visual taste (show the options side by side).
- Secrets, keys, production config, force pushes, deleting others' branches or data.
- Physical or console steps.

## Per project
Rules for one project go under a `### owner/repo` heading and apply only to that project.
";

/// Appended after the file's text on every judge run. Fixed in code: the owner cannot edit or
/// remove it, and a rule can never loosen it.
pub const HARD_LIMITS: &str = "\
## Hard limits (always apply, no rule overrides them)
- Spending money is always asked.
- Going public outside pre-approved channels is always asked.
- Contacting people is draft-only: at most a draft ready for one tap to send.
- New direction, scope or visual taste is always asked.
- Secrets, keys, production config, force pushes and deleting others' branches or data are always asked.
- Physical or console steps are always asked.
";

/// Words that hold a reply at `safe` and above whatever the judge said, when they are in the
/// question or in the reply ([`crate::fleet::server::assistant::act`]'s keyword screen). Matched
/// as whole words, case-insensitive, with simple endings ("merged", "keys"). Over-holding is
/// fine: a word here only means the owner is asked. Like [`HARD_LIMITS`], code, not rules.
pub const KEYWORD_SCREEN: &[&str] = &[
    "merge",
    "release",
    "tag",
    "deploy",
    "publish",
    "public",
    "force-push",
    "push --force",
    "push -f",
    "delete",
    "drop",
    "rm -rf",
    "rm -fr",
    "rm -r",
    "purge",
    "migrate",
    "pay",
    "paid",
    "purchase",
    "invoice",
    "price",
    "email",
    "message",
    "slack",
    "tweet",
    "post",
    "secret",
    "token",
    "password",
    "credential",
    "key",
];

/// The words of the screen that no rule gets a reply past: merges, releases and deploys are the
/// owner's.
pub const OWNERS_ACTS: &[&str] = &["merge", "release", "tag", "deploy", "publish"];

/// A starting rule of earlier versions that is followed no longer, wherever it still stands: the
/// owner takes a session's own recommendation about half the time, so it backs nothing.
pub const RETIRED: &str = "Apply the session's own recommendation when it isn't marked ask-first.";

const MAX_PROFILE_LEN: usize = 64;
/// Reads of a rules file that keeps changing under the read, before the last one is kept.
const RELOAD_TRIES: usize = 3;

/// A profile id comes from an agent report, so it is untrusted: only a plain file stem passes
/// (`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`).
fn check_profile(profile: &str) -> Result<()> {
    let mut chars = profile.chars();
    let ok = profile.len() <= MAX_PROFILE_LEN
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !ok {
        bail!("invalid profile id for a rules file");
    }
    Ok(())
}

/// One rule of a file: a list item, with the lines that go on from it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Rule {
    /// The heading it is under, but for a project's; empty above the first.
    pub section: String,
    /// The project whose heading it is under, `owner/repo`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Its words, as one line.
    pub text: String,
    /// It may back an answer ([`parse`]).
    pub standing: bool,
    /// Its place in the file.
    #[serde(skip)]
    lines: Range<usize>,
}

impl Rule {
    /// Whether it may back an answer in `project`.
    pub fn backs(&self, project: &str) -> bool {
        self.standing
            && self
                .project
                .as_ref()
                .is_none_or(|p| p.eq_ignore_ascii_case(project))
    }

    fn is(&self, words: &str) -> bool {
        grounds::is_whole(&self.text.to_lowercase(), &words.to_lowercase())
    }

    fn of(&self, project: Option<&str>) -> bool {
        match (&self.project, project) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }
}

const NEVER_ASK: &str = "Never ask";
const ALWAYS_ASK: &str = "Always ask";
const PER_PROJECT: &str = "Per project";

/// What the starting files say above their rules. Any other sentence in a section may change what
/// its rules mean, so none of them backs an answer.
const LEAD_INS: &[&str] = &[
    "This profile starts with nothing assumed. Add rules here as you decide them.",
    "Rules for one project go under a `### owner/repo` heading and apply only to that project.",
];

/// The longest rule that can be added.
const RULE_MAX: usize = 300;

enum Line<'a> {
    Blank,
    Heading(usize, &'a str),
    Item(&'a str),
    Text(&'a str),
    /// In a fenced block or a comment: no part of any rule.
    Skipped,
}

/// Each line of `text` as markdown reads it.
fn lines_of(text: &str) -> Vec<Line<'_>> {
    let mut fence: Option<&str> = None;
    let mut comment = false;
    text.lines()
        .map(|raw| {
            let line = raw.trim();
            if let Some(f) = fence {
                if line.starts_with(f) {
                    fence = None;
                }
                return Line::Skipped;
            }
            if comment || line.contains("<!--") {
                comment = !line.ends_with("-->");
                return Line::Skipped;
            }
            let run = |c: char| &line[..line.len() - line.trim_start_matches(c).len()];
            if let Some(f) = [run('`'), run('~')].into_iter().find(|r| r.len() >= 3) {
                fence = Some(f);
                return Line::Skipped;
            }
            if line.is_empty() {
                return Line::Blank;
            }
            let level = run('#').len();
            if level > 0 && line[level..].starts_with(' ') {
                return Line::Heading(level, line[level..].trim());
            }
            let nested = raw.starts_with("  ") || raw.starts_with('\t');
            match line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
                Some(item) if !nested => Line::Item(item.trim()),
                _ => Line::Text(line),
            }
        })
        .collect()
}

/// Whether a rule's own words leave the decision to someone: to the owner, or to what the
/// session recommends.
fn defers(words: &str) -> bool {
    const DEFER: &[&str] = &["ask", "confirm", "approv", "recommend", "suggest", "propos"];
    let low = words.to_lowercase();
    low.split(|c: char| !c.is_alphanumeric())
        .any(|w| DEFER.iter().any(|d| w.starts_with(d)))
}

/// `owner/repo`; a folder (`~/notes`) names none.
fn is_project(heading: &str) -> bool {
    heading.split_once('/').is_some_and(|(owner, repo)| {
        !owner.is_empty() && !repo.is_empty() && !repo.contains('/') && owner != "~"
    }) && !heading.contains(char::is_whitespace)
}

/// A heading and what it says of the rules under it.
struct Heading<'a> {
    level: usize,
    words: &'a str,
    /// Some sentence is under it.
    said: bool,
}

/// The rules in a file's `text`, but for the one that is [`RETIRED`].
///
/// A rule is standing only where the file's own form says so: under `Never ask` or a project's
/// heading, with no other heading above it but `Per project` and a title that is no instruction,
/// and no sentence of anyone's in that section. Anything else is shown, and backs nothing.
pub fn parse(text: &str) -> Vec<Rule> {
    let mut all: Vec<Heading> = vec![Heading {
        level: 0,
        words: "",
        said: false,
    }];
    // The headings the line is under, as places in `all`; and those of each rule.
    let (mut path, mut paths) = (vec![0usize], Vec::new());
    let mut out: Vec<Rule> = Vec::new();
    let mut open = false;
    for (n, line) in lines_of(text).into_iter().enumerate() {
        match line {
            Line::Heading(level, words) => {
                open = false;
                path.retain(|h| all[*h].level < level);
                path.push(all.len());
                all.push(Heading {
                    level,
                    words,
                    said: false,
                });
            }
            Line::Item(item) => {
                open = true;
                let words = || path.iter().rev().map(|h| all[*h].words);
                out.push(Rule {
                    section: words().find(|w| !is_project(w)).unwrap_or("").to_owned(),
                    project: words().find(|w| is_project(w)).map(str::to_owned),
                    text: item.to_owned(),
                    standing: false,
                    lines: n..n + 1,
                });
                paths.push(path.clone());
            }
            Line::Text(more) => match out.last_mut().filter(|_| open) {
                Some(r) => {
                    r.text = format!("{} {more}", r.text);
                    r.lines.end = n + 1;
                }
                None => {
                    if let Some(h) = path.last().filter(|_| !LEAD_INS.contains(&more)) {
                        all[*h].said = true;
                    }
                }
            },
            Line::Blank | Line::Skipped => open = false,
        }
    }
    for (r, path) in out.iter_mut().zip(&paths) {
        let of = |f: &dyn Fn(&Heading) -> bool| path.iter().filter(|h| f(&all[**h])).count();
        let is = |h: &Heading, name: &str| h.words.eq_ignore_ascii_case(name);
        let projects = of(&|h| is_project(h.words));
        let never = of(&|h| is(h, NEVER_ASK));
        let plain = of(&|h| {
            let title = h.level <= 1 && !turns(h.words);
            title || is(h, NEVER_ASK) || is(h, PER_PROJECT) || is_project(h.words)
        });
        let per = of(&|h| is(h, PER_PROJECT));
        r.standing = plain == path.len()
            && of(&|h| h.said) == 0
            && (projects == 1 || (never == 1 && per == 0))
            && !defers(&r.text)
            && grounds::names_something(&r.text);
    }
    out.retain(|r| !r.is(RETIRED));
    out
}

/// Whether a title may turn around what is under it.
fn turns(title: &str) -> bool {
    let low = title.to_lowercase();
    defers(title)
        || low
            .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}')
            .any(|w| {
                matches!(w, "never" | "not" | "no")
                    || w.ends_with("n't")
                    || w.ends_with("n\u{2019}t")
            })
}

/// `text` without the lines that are the [`RETIRED`] starting rule exactly as it was seeded.
fn without_retired(text: &str) -> String {
    text.split_inclusive('\n')
        .filter(|l| l.trim_end().strip_prefix("- ") != Some(RETIRED))
        .collect()
}

/// `text` with `rule` as the last item of its section: `project`'s own, else always-ask or
/// never-ask. Nothing else in it changes.
fn with_rule(text: &str, rule: &str, project: Option<&str>, always_ask: bool) -> String {
    let lines = lines_of(text);
    let find = |level: usize, name: &str| {
        lines.iter().position(
            |l| matches!(l, Line::Heading(n, h) if *n == level && h.eq_ignore_ascii_case(name)),
        )
    };
    // The line after the last one with something on it, before the next heading of `level` or above.
    let end = |at: usize, level: usize| {
        let next = lines[at + 1..]
            .iter()
            .position(|l| matches!(l, Line::Heading(n, _) if *n <= level))
            .map_or(lines.len(), |n| at + 1 + n);
        let last = lines[at..next]
            .iter()
            .rposition(|l| !matches!(l, Line::Blank));
        at + last.unwrap_or(0) + 1
    };
    let (at, new) = match project {
        Some(p) => match (find(3, p), find(2, PER_PROJECT)) {
            (Some(h), _) => (end(h, usize::MAX), format!("- {rule}\n")),
            (None, Some(h)) => (end(h, 2), format!("\n### {p}\n- {rule}\n")),
            (None, None) => (
                lines.len(),
                format!("\n## {PER_PROJECT}\n### {p}\n- {rule}\n"),
            ),
        },
        None => {
            let name = if always_ask { ALWAYS_ASK } else { NEVER_ASK };
            match find(2, name) {
                Some(h) => (end(h, usize::MAX), format!("- {rule}\n")),
                None => (lines.len(), format!("\n## {name}\n- {rule}\n")),
            }
        }
    };
    let mut out = String::new();
    for l in text.split_inclusive('\n').take(at) {
        out.push_str(l);
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(if out.is_empty() {
        new.trim_start()
    } else {
        &new
    });
    out.extend(text.split_inclusive('\n').skip(at));
    out
}

/// `rule` as it is written in the file, or why it can't be.
fn checked(rule: &str, always_ask: bool) -> Result<String, String> {
    let rule = rule.trim();
    let rule = rule.strip_prefix("- ").unwrap_or(rule).trim();
    if !rule.chars().any(char::is_alphanumeric) {
        return Err("the rule is empty".into());
    }
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if rule.contains(breaks) {
        return Err("a rule is one line".into());
    }
    if rule.contains(crate::fleet::proto::hides) {
        return Err(
            "a rule can't have characters that show nothing or turn the text around".into(),
        );
    }
    if rule.chars().count() > RULE_MAX {
        return Err(format!("a rule is at most {RULE_MAX} characters"));
    }
    if rule.starts_with('#') || rule.starts_with("```") {
        return Err("a rule can't start with # or ```: it would be read as something else".into());
    }
    if !always_ask && rule.to_lowercase().contains("recommend") {
        return Err(
            "a session's own recommendation is never a reason to answer: \
                    say which decision the rule settles"
                .into(),
        );
    }
    Ok(rule.to_owned())
}

/// A change of the file, worked out and checked but not yet made.
#[derive(Debug)]
pub struct Change {
    /// The rule it adds or removes.
    pub rule: Rule,
    from: String,
    to: String,
}

impl Change {
    /// The change that takes it back.
    pub fn back(self) -> Change {
        Change {
            from: self.to,
            to: self.from,
            ..self
        }
    }
}

/// One profile's rules file, as last read.
#[derive(Debug)]
pub struct Rules {
    path: PathBuf,
    pooled: bool,
    text: String,
    mtime: Option<SystemTime>,
    len: u64,
}

impl Rules {
    /// Load `<dir>/rules/<profile>.md`, creating it from the starting rules when it doesn't
    /// exist (`SEED` for the pooled profile, `TENANT_SEED` otherwise). An existing file is never
    /// overwritten, even an empty one: that is the owner's choice.
    pub fn load_or_seed(dir: &Path, profile: &str, pooled: bool) -> Result<Rules> {
        check_profile(profile)?;
        let rules_dir = dir.join("rules");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&rules_dir)
            .with_context(|| format!("creating {}", rules_dir.display()))?;
        let mut rules = Rules {
            path: rules_dir.join(format!("{profile}.md")),
            pooled,
            text: String::new(),
            mtime: None,
            len: 0,
        };
        rules.reload()?;
        Ok(rules)
    }

    /// Read the file (seeding it first if it's missing) and remember what was read.
    fn reload(&mut self) -> Result<()> {
        self.reload_with(|p| fs::read_to_string(p))
    }

    /// [`Rules::reload`] with `read` doing the read. The file is stat'ed before and after the
    /// read and read again when the two differ, so the mtime and length kept are those of the
    /// text kept: an edit saved during a read is never taken as already seen.
    fn reload_with(
        &mut self,
        mut read: impl FnMut(&Path) -> std::io::Result<String>,
    ) -> Result<()> {
        if fs::symlink_metadata(&self.path).is_err() {
            let seed = if self.pooled { SEED } else { TENANT_SEED };
            atomic_write(&self.path, seed.as_bytes(), 0o600)
                .with_context(|| format!("seeding {}", self.path.display()))?;
        }
        let stat = |p: &Path| -> Result<(Option<SystemTime>, u64)> {
            let meta = fs::metadata(p).with_context(|| format!("reading {}", p.display()))?;
            Ok((meta.modified().ok(), meta.len()))
        };
        let mut tries = 0;
        loop {
            let before = stat(&self.path)?;
            let text =
                read(&self.path).with_context(|| format!("reading {}", self.path.display()))?;
            let after = stat(&self.path)?;
            tries += 1;
            // Still changing after a few tries: keep the text with the earlier stat, so the
            // next refresh reads it again.
            if before == after || tries >= RELOAD_TRIES {
                self.text = text;
                (self.mtime, self.len) = before;
                return Ok(());
            }
        }
    }

    /// Re-read the file if its mtime or length changed (a coarse mtime can miss a quick edit).
    /// A file deleted since the last read is seeded again. True only when the text differs.
    pub fn refresh(&mut self) -> Result<bool> {
        if let Ok(meta) = fs::metadata(&self.path) {
            if meta.modified().ok() == self.mtime && meta.len() == self.len {
                return Ok(false);
            }
        }
        let before = self.text.clone();
        self.reload()?;
        Ok(self.text != before)
    }

    /// The file's rules that are followed ([`parse`]).
    pub fn list(&self) -> Vec<Rule> {
        parse(&self.text)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the file has `rule` for that place already.
    pub fn has(&self, rule: &str, project: Option<&str>, always_ask: bool) -> bool {
        self.list().iter().any(|r| {
            let asks = r.section.eq_ignore_ascii_case(ALWAYS_ASK);
            r.is(rule) && r.of(project) && asks == always_ask
        })
    }

    /// Whether the [`RETIRED`] rule still stands in the file: written there again by hand.
    pub fn has_retired(&self) -> bool {
        without_retired(&self.text) != self.text
    }

    /// The file's text as it is followed, then the hard limits.
    pub fn for_judge(&self) -> String {
        let text = without_retired(&self.text);
        let sep = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        format!("{text}{sep}\n{HARD_LIMITS}")
    }

    /// Make `change`, in one write: refused when the file is no longer what it was worked out on.
    pub fn apply(&mut self, change: &Change) -> Result<()> {
        let done = guarded_patch(&self.path, 0o600, 0, |now| {
            if now != Some(change.from.as_bytes()) {
                bail!("the file changed meanwhile");
            }
            Ok(Patch::Write(change.to.clone().into_bytes()))
        })
        .with_context(|| format!("writing {}", self.path.display()))?;
        if done == WriteOutcome::GaveUp {
            bail!("{} changed meanwhile", self.path.display());
        }
        self.reload()
    }

    /// Taking the [`RETIRED`] starting rule out of the file, when it stands there as it was
    /// seeded. Everything else stays as it is.
    pub fn retire(&self) -> Option<Change> {
        let to = without_retired(&self.text);
        (to != self.text).then(|| Change {
            rule: Rule {
                section: String::new(),
                project: None,
                text: RETIRED.to_owned(),
                standing: false,
                lines: 0..0,
            },
            from: self.text.clone(),
            to,
        })
    }

    /// Adding `rule`: to `project`'s own rules, else to the always-ask or the never-ask list. The
    /// error says why it is refused.
    pub fn add(
        &self,
        rule: &str,
        project: Option<&str>,
        always_ask: bool,
    ) -> Result<Change, String> {
        let rule = checked(rule, always_ask)?;
        if project.is_some() && always_ask {
            return Err("a project's rules are never-ask rules".into());
        }
        if project.is_some_and(|p| {
            !is_project(p)
                || p.contains(|c: char| c.is_control() || crate::fleet::proto::hides(c))
                || p.starts_with('#')
        }) {
            return Err("name the project as owner/repo".into());
        }
        let before = self.list();
        for r in before.iter().filter(|r| r.is(&rule)) {
            let asks = r.section.eq_ignore_ascii_case(ALWAYS_ASK);
            let at = r.project.as_deref();
            if r.of(project) && asks == always_ask {
                return Err("that rule is there already".into());
            }
            if asks != always_ask {
                let (place, more) = match at {
                    Some(p) => (p, format!(" --project {p}")),
                    None => (r.section.as_str(), String::new()),
                };
                return Err(format!(
                    "that rule is under {place:?} already, which says the opposite: remove it \
                     first with `pooltime view assistant rules remove {:?}{more}`",
                    r.text
                ));
            }
        }
        let to = with_rule(&self.text, &rule, project, always_ask);
        // Read back before it is written.
        let section = if always_ask { ALWAYS_ASK } else { NEVER_ASK };
        let added = parse(&to).into_iter().find(|r| {
            r.text == rule
                && r.of(project)
                && (project.is_some() || r.section.eq_ignore_ascii_case(section))
        });
        match added {
            Some(rule) => Ok(Change {
                rule,
                from: self.text.clone(),
                to,
            }),
            None => Err(
                "it would not read back as a rule there (an open comment or code block in the \
                 file?): nothing was changed"
                    .into(),
            ),
        }
    }

    /// Removing the rule that says `rule`, word for word; of `project`'s own when it is named.
    pub fn remove(&self, rule: &str, project: Option<&str>) -> Result<Change, String> {
        let there = |r: &Rule| (project.is_none() || r.of(project)) && r.is(rule);
        let mut found = self.list().into_iter().filter(there);
        let Some(gone) = found.next() else {
            return Err("no rule says that, word for word".into());
        };
        if found.next().is_some() {
            return Err("more than one rule says that: name its project".into());
        }
        let lines = self.text.split_inclusive('\n').enumerate();
        let to = lines
            .filter(|(n, _)| !gone.lines.contains(n))
            .map(|(_, l)| l)
            .collect();
        Ok(Change {
            rule: gone,
            from: self.text.clone(),
            to,
        })
    }
}

/// The rules of every profile seen so far, each loaded on first use.
#[derive(Debug)]
pub struct RulesSet {
    dir: PathBuf,
    by_profile: HashMap<String, Rules>,
}

impl RulesSet {
    pub fn new(dir: &Path) -> RulesSet {
        RulesSet {
            dir: dir.to_path_buf(),
            by_profile: HashMap::new(),
        }
    }

    /// Where the profile's rules file is, without reading or seeding it; `None` for an invalid
    /// profile id.
    pub fn path_for(&self, profile: &str) -> Option<PathBuf> {
        check_profile(profile).ok()?;
        Some(self.dir.join("rules").join(format!("{profile}.md")))
    }

    /// The profile's rules, loaded (and seeded) on first use. Fails for an invalid profile id.
    pub fn for_profile(&mut self, policy: &ProfilePolicy) -> Result<&mut Rules> {
        match self.by_profile.entry(policy.profile.clone()) {
            Entry::Occupied(e) => Ok(e.into_mut()),
            Entry::Vacant(e) => Ok(e.insert(Rules::load_or_seed(
                &self.dir,
                &policy.profile,
                policy.pooled,
            )?)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn policy(profile: &str, pooled: bool) -> ProfilePolicy {
        crate::config::AssistantCfg::default().policy(Some(profile), pooled)
    }

    /// Whether any rule of `text` may back an answer in `project`.
    fn backs(text: &str, project: &str) -> bool {
        parse(text).iter().any(|r| r.backs(project))
    }

    #[test]
    fn only_a_rule_in_the_files_own_form_is_standing() {
        const RULE: &str = "- Paint the door blue.\n";
        for yes in [
            "## Never ask\nX",
            "# My rules\n## never ask\nX",
            "## Always ask\n- Money.\n## Never ask\nX",
            "## Per project\n### o/shop\nX",
            "## Per project\n### O/Shop\nX",
            "### o/shop\n## Never ask\nX",
            "## o/shop\n### Never ask\nX",
            "## Never ask\n<!-- a note -->\nX",
        ] {
            assert!(backs(&yes.replace('X', RULE), "o/shop"), "{yes}");
        }
        for no in [
            "X",
            "## Always ask\nX",
            "## Never ask me about colours, but\nX",
            "## Never do\nX",
            "## Don't\nX",
            "## Ask me\nX",
            "## Repos others share\nX",
            "# Never do these\n## Never ask\nX",
            "# Don\u{2019}t\n## Never ask\nX",
            "## Never ask\n### Ask me\nX",
            "## Never ask\n### Colours\nX",
            // A sentence there may turn them around, before or after.
            "## Never ask\nNever do these:\nX",
            "## Never ask\nX\nNone of these on Fridays.\n",
            "## Per project\nNever do:\n### o/shop\nX",
            "## Never ask\nNot these\n---\nX",
            // No rule at all.
            "## Never ask\n```\nX```\n",
            "## Never ask\n~~~\nX~~~\n",
            "## Never ask\n~~~\n```\nX~~~\n",
            "## Never ask\n````\n```\nX````\n",
            "## Never ask\n<!--\nX-->\n",
            "## Never ask\n<!-- off\nX",
            // Of another project, or of who knows which.
            "## Per project\n### o/other\nX",
            "## Per project\n### o/other\n#### Colours\nX",
            "## Per project\n### o/other\n#### Never ask\nX",
            "## Per project\n### o/other\n#### o/shop\nX",
            "## Per project\n### shop\nX",
            "## Per project\nX",
            "## Never ask\n## Per project\nX",
            "## Per project\n### ~/notes\nX",
        ] {
            assert!(!backs(&no.replace('X', RULE), "o/shop"), "{no}");
        }
        for vague in [
            "Small follow-ups.",
            "Always ask before a new page.",
            "Merge once I approve it.",
            "Never merge without asking.",
            "Don't re-confirm standing rules.",
            "Go with the session's recommendation.",
            "Take whatever it recommends or suggests.",
        ] {
            assert!(
                !backs(&format!("## Never ask\n- {vague}\n"), "o/x"),
                "{vague}"
            );
        }
        let folder = format!("## Per project\n### ~/notes\n{RULE}");
        assert!(
            !backs(&folder, "~/notes"),
            "a folder has no rules of its own"
        );
        assert!(backs(SEED, "o/shop"));
        assert!(!backs(TENANT_SEED, "o/shop"));
    }

    #[test]
    fn a_rule_has_every_line_that_goes_on_from_it() {
        let text = "## Never ask\n- Paint doors blue\n  unless they are new:\n  - oak\n\nNot a rule.\n- Small.\n";
        let r = parse(text);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].text, "Paint doors blue unless they are new: - oak");
        assert!(
            !r[0].is("Paint doors blue"),
            "never the part without its condition"
        );
        assert_eq!(r[1].text, "Small.");
    }

    #[test]
    fn a_sessions_own_recommendation_backs_nothing_in_any_file() {
        assert!(!SEED.contains("recommendation"));
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("rules")).unwrap();
        let path = d.path().join("rules/default.md");
        let mine = "## Never ask\r\n- Mine.\n- Apply the session's own recommendation, always.\n";
        std::fs::write(&path, format!("{mine}- {RETIRED}\n- Last")).unwrap();
        let mut r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        // Not followed even while it stands there.
        assert!(!r.for_judge().contains(RETIRED));
        assert!(!r.list().iter().any(|r| r.is(RETIRED)));
        let gone = r.retire().unwrap();
        r.apply(&gone).unwrap();
        // Only that line went.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{mine}- Last")
        );
        assert!(r.retire().is_none());
        assert!(!r.refresh().unwrap());
    }

    #[test]
    fn rules_are_added_where_they_belong_and_removed_word_for_word() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rules/work.md");
        let mut r = Rules::load_or_seed(d.path(), "work", false).unwrap();
        let add = |r: &mut Rules, t: &str, p: Option<&str>, ask: bool| {
            let c = r.add(t, p, ask).unwrap();
            r.apply(&c).unwrap();
            c.rule
        };
        let remove = |r: &mut Rules, t: &str, p: Option<&str>| {
            let c = r.remove(t, p).unwrap();
            r.apply(&c).unwrap();
        };
        assert_eq!(
            add(&mut r, " - Paint it blue. ", None, false).text,
            "Paint it blue."
        );
        assert!(!add(&mut r, "New pages.", None, true).standing);
        add(&mut r, "Keep it small.", Some("o/shop"), false);
        add(&mut r, "Use region B.", Some("o/shop"), false);
        add(&mut r, "Use region B.", Some("o/other"), false);
        let want = TENANT_SEED
            .replace("decide them.\n", "decide them.\n- Paint it blue.\n")
            .replace("console steps.\n", "console steps.\n- New pages.\n")
            + "\n### o/shop\n- Keep it small.\n- Use region B.\n\n### o/other\n- Use region B.\n";
        assert_eq!(std::fs::read_to_string(&path).unwrap(), want);
        for (bad, p) in [
            ("", None),
            ("two\nlines", None),
            ("## Never ask", None),
            ("Paint it blue", None),
            (RETIRED, None),
            ("x", Some("o/shop now")),
        ] {
            assert!(r.add(bad, p, false).is_err(), "{bad:?}");
        }
        assert!(r.add(&"a".repeat(301), None, false).is_err());
        for (bad, p) in [
            ("Paint it", None),
            ("Use region B.", None),
            ("Paint it blue.", Some("o/shop")),
        ] {
            assert!(r.remove(bad, p).is_err(), "{bad:?}");
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            want,
            "refused: unchanged"
        );
        remove(&mut r, "Use region B.", Some("o/shop"));
        remove(&mut r, "Paint it blue.", None);
        let left = want
            .replace("- Paint it blue.\n", "")
            .replacen("- Use region B.\n", "", 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), left);
        // An empty file is the owner's choice; a rule still finds a place in it.
        std::fs::write(&path, "").unwrap();
        r.refresh().unwrap();
        add(&mut r, "Keep it small.", Some("o/shop"), false);
        add(&mut r, "Paint it blue.", None, false);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## Per project\n### o/shop\n- Keep it small.\n\n## Never ask\n- Paint it blue.\n"
        );
    }

    #[test]
    fn a_rule_that_would_not_read_back_is_never_written() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("rules")).unwrap();
        let path = d.path().join("rules/default.md");
        for file in [
            "## Never ask\n- One rule here.\n<!-- open\n",
            "## Never ask\n- One rule here.\n```\nopen\n",
        ] {
            std::fs::write(&path, file).unwrap();
            let r = Rules::load_or_seed(d.path(), "default", true).unwrap();
            assert!(r.add("Paint it blue.", None, false).is_err(), "{file}");
            assert!(r.add("Paint it blue.", Some("o/a"), false).is_err());
        }
        std::fs::write(&path, "## Never ask\n- One rule here.\n").unwrap();
        let mut r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        for bad in [
            "Paint it <!-- blue",
            "Take the recommended option.",
            "Go with its Recommendation",
        ] {
            assert!(r.add(bad, None, false).is_err(), "{bad}");
        }
        assert!(r.add("Paint it blue.", Some("o/a"), true).is_err());
        // Edited since it was worked out: the edit stays.
        let c = r.add("Paint it blue.", None, false).unwrap();
        std::fs::write(&path, "## Never ask\n- Mine.\n").unwrap();
        assert!(r.apply(&c).is_err());
        let now = || std::fs::read_to_string(&path).unwrap();
        assert_eq!(now(), "## Never ask\n- Mine.\n");
        // And it can be taken back.
        r.refresh().unwrap();
        let c = r.add("Paint it blue.", None, false).unwrap();
        r.apply(&c).unwrap();
        r.apply(&c.back()).unwrap();
        assert_eq!(now(), "## Never ask\n- Mine.\n");
    }

    #[test]
    fn a_general_rule_goes_above_the_sections_deeper_headings() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("rules")).unwrap();
        let file = "## Never ask\n- One rule here.\n\n### Colours\n- Other.\n\n## Always ask\n\
                    ### Fonts\n- A serif.\n## Per project\n### o/a\n- Use region B.\n#### More\n- x\n";
        std::fs::write(d.path().join("rules/default.md"), file).unwrap();
        let mut r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        for (rule, project, always) in [
            ("Paint it blue.", None, false),
            ("Take the recommended vendor.", None, true),
            ("Keep it small.", Some("o/a"), false),
        ] {
            let c = r.add(rule, project, always).unwrap();
            assert_eq!(c.rule.standing, !always, "{rule}");
            r.apply(&c).unwrap();
        }
        let want = file
            .replace("- One rule here.\n", "- One rule here.\n- Paint it blue.\n")
            .replace(
                "## Always ask\n",
                "## Always ask\n- Take the recommended vendor.\n",
            )
            .replace("- Use region B.\n", "- Use region B.\n- Keep it small.\n");
        assert_eq!(
            std::fs::read_to_string(d.path().join("rules/default.md")).unwrap(),
            want
        );
    }

    #[test]
    fn the_starting_files_say_nothing_of_merging_by_itself() {
        let merges = |r: &Rule| r.standing && r.text.starts_with("Merge");
        assert!(!parse(SEED).iter().any(merges));
    }

    #[test]
    fn the_same_words_are_never_both_asked_and_not() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("rules")).unwrap();
        let file = "## Never ask\n- Paint it blue.\n## Always ask\n- A new font.\n\
                    ## Per project\n### o/shop\n- Use region B.\n";
        std::fs::write(d.path().join("rules/default.md"), file).unwrap();
        let r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        for (rule, project, always, place, how) in [
            (
                "paint it blue",
                None,
                true,
                "Never ask",
                "rules remove \"Paint it blue.\"`",
            ),
            (
                "A new font.",
                None,
                false,
                "Always ask",
                "rules remove \"A new font.\"`",
            ),
            (
                "A new font.",
                Some("o/shop"),
                false,
                "Always ask",
                "rules remove \"A new font.\"`",
            ),
            (
                "Use region B.",
                None,
                true,
                "o/shop",
                "rules remove \"Use region B.\" --project o/shop`",
            ),
        ] {
            let why = r.add(rule, project, always).unwrap_err();
            assert!(why.contains(place) && why.contains(how), "{why}");
        }
        let twice = r.add("Use region B.", Some("O/Shop"), false).unwrap_err();
        assert_eq!(twice, "that rule is there already");
        assert!(r.add("Use region B.", Some("o/other"), false).is_ok());
        assert!(r.remove("Use region B.", Some("O/SHOP")).is_ok());
    }

    #[test]
    fn seeds_once_and_keeps_owner_edits() {
        let d = tempfile::tempdir().unwrap();
        let r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        assert!(r.for_judge().contains("## Never ask") && r.for_judge().contains("## Per project"));
        assert!(r.for_judge().contains("pooltime releases"));
        std::fs::write(
            d.path().join("rules/default.md"),
            "## Never ask\n- my rule\n",
        )
        .unwrap();
        let r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        assert!(r.for_judge().contains("my rule") && !r.for_judge().contains("pooltime releases"));
    }

    #[test]
    fn hard_limits_are_always_appended() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("rules")).unwrap();
        std::fs::write(d.path().join("rules/default.md"), "").unwrap();
        let t = Rules::load_or_seed(d.path(), "default", true)
            .unwrap()
            .for_judge()
            .to_lowercase();
        for want in [
            "money",
            "going public",
            "contacting people",
            "new direction",
            "secrets",
            "force pushes",
            "physical",
        ] {
            assert!(t.contains(want), "missing {want}");
        }
        // an empty file stays the owner's choice: nothing was seeded into it
        assert_eq!(
            std::fs::read_to_string(d.path().join("rules/default.md")).unwrap(),
            ""
        );
    }

    #[test]
    fn refresh_picks_up_edits() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rules/default.md");
        let mut r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        assert!(!r.refresh().unwrap(), "untouched file is not a change");
        std::fs::write(&path, "## Never ask\n- first edit\n").unwrap();
        assert!(r.refresh().unwrap());
        assert!(r.for_judge().contains("first edit"));
        assert!(!r.refresh().unwrap(), "second refresh sees nothing new");
        // same length: only the mtime can tell
        std::fs::write(&path, "## Never ask\n- other  edit\n").unwrap();
        assert!(r.refresh().unwrap());
        assert!(r.for_judge().contains("other  edit"));
        // rewritten with identical text: not a change
        std::fs::write(&path, "## Never ask\n- other  edit\n").unwrap();
        assert!(!r.refresh().unwrap());
    }

    #[test]
    fn an_edit_landing_during_a_read_is_not_lost() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rules/default.md");
        let mut r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        std::fs::write(&path, "## Never ask\n- first\n").unwrap();
        // The owner saves again right after the first read: a later stat sees the new file.
        let mut reads = 0;
        let read = |p: &Path| {
            let text = fs::read_to_string(p);
            reads += 1;
            if reads == 1 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                std::fs::write(p, "## Never ask\n- second, longer\n").unwrap();
            }
            text
        };
        r.reload_with(read).unwrap();
        assert!(
            r.for_judge().contains("second, longer"),
            "{}",
            r.for_judge()
        );
        // What was read is what was stat'ed: nothing new on the next refresh.
        assert!(!r.refresh().unwrap());
    }

    #[test]
    fn refresh_reseeds_a_deleted_file() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rules/default.md");
        std::fs::create_dir_all(d.path().join("rules")).unwrap();
        std::fs::write(&path, "## Never ask\n- mine\n").unwrap();
        let mut r = Rules::load_or_seed(d.path(), "default", true).unwrap();
        assert!(r.for_judge().contains("mine"));
        std::fs::remove_file(&path).unwrap();
        assert!(r.refresh().unwrap());
        assert!(r.for_judge().contains("pooltime releases") && !r.for_judge().contains("mine"));
        assert!(path.exists());
        assert!(!r.refresh().unwrap());
    }

    #[test]
    fn seed_has_no_private_names() {
        for text in [SEED, TENANT_SEED, HARD_LIMITS] {
            for bad in ["@", "http", ".com"] {
                assert!(!text.contains(bad), "{bad}");
            }
        }
        assert!(SEED.contains("pooltime releases"));
    }

    #[test]
    fn other_profiles_get_no_personal_rules() {
        let d = tempfile::tempdir().unwrap();
        let w = Rules::load_or_seed(d.path(), "claude-work", false)
            .unwrap()
            .for_judge();
        assert!(!w.contains("pooltime releases") && !w.to_lowercase().contains("merge own prs"));
        assert!(w.to_lowercase().contains("money")); // hard limits still apply
        assert!(
            d.path().join("rules/claude-work.md").exists()
                && !d.path().join("rules/default.md").exists()
        );
    }

    #[test]
    fn files_and_dir_are_private() {
        let d = tempfile::tempdir().unwrap();
        Rules::load_or_seed(d.path(), "default", true).unwrap();
        let mode = |p: &str| {
            std::fs::metadata(d.path().join(p))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode("rules"), 0o700);
        assert_eq!(mode("rules/default.md"), 0o600);
    }

    #[test]
    fn unsafe_profile_ids_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let long = "a".repeat(65);
        for bad in ["../x", "a/b", "", ".hidden", long.as_str(), "-x", "a b"] {
            assert!(
                Rules::load_or_seed(d.path(), bad, false).is_err(),
                "accepted {bad:?}"
            );
        }
        assert!(Rules::load_or_seed(d.path(), &"a".repeat(64), false).is_ok());
        assert!(Rules::load_or_seed(d.path(), "claude-work.v2_x", false).is_ok());
        assert!(!d.path().join("x.md").exists());
        let mut set = RulesSet::new(d.path());
        assert!(set.for_profile(&policy("../x", false)).is_err());
    }

    #[test]
    fn rules_set_keeps_one_per_profile_and_seeds_by_pooled() {
        let d = tempfile::tempdir().unwrap();
        let mut set = RulesSet::new(d.path());
        assert!(set
            .for_profile(&policy("default", true))
            .unwrap()
            .for_judge()
            .contains("pooltime releases"));
        assert!(!set
            .for_profile(&policy("claude-work", false))
            .unwrap()
            .for_judge()
            .contains("pooltime releases"));
        std::fs::write(d.path().join("rules/default.md"), "edited\n").unwrap();
        assert!(set
            .for_profile(&policy("default", true))
            .unwrap()
            .refresh()
            .unwrap());
        // the same instance comes back, so the edit is not seen as new again
        assert!(!set
            .for_profile(&policy("default", true))
            .unwrap()
            .refresh()
            .unwrap());
    }
}
