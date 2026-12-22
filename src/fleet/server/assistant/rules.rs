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
- Merge my own PRs on personal repos once CI is green.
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
    /// The `##` heading it is under; empty above the first.
    pub section: String,
    /// The `###` heading it is under: `owner/repo` for a rule of one project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Its words, as one line.
    pub text: String,
    /// It may back an answer: a standing rule, not one that says to ask or is too short to name
    /// a decision.
    pub standing: bool,
    /// Its place in the file.
    #[serde(skip)]
    lines: Range<usize>,
}

impl Rule {
    /// Whether it may back an answer in `project`.
    pub fn backs(&self, project: &str) -> bool {
        let scoped = |h: &String| h.contains('/') || self.section.eq_ignore_ascii_case(PER_PROJECT);
        self.standing
            && self
                .project
                .as_ref()
                .is_none_or(|h| !scoped(h) || h == project)
    }

    fn is(&self, words: &str) -> bool {
        grounds::is_whole(&self.text, words)
    }
}

const NEVER_ASK: &str = "Never ask";
const ALWAYS_ASK: &str = "Always ask";
const PER_PROJECT: &str = "Per project";

/// The longest rule that can be added.
const RULE_MAX: usize = 300;

enum Line<'a> {
    Blank,
    Heading(usize, &'a str),
    Item(&'a str),
    Text(&'a str),
}

/// Each line of `text` as markdown reads it; a fenced block is text.
fn lines_of(text: &str) -> Vec<Line<'_>> {
    let mut fenced = false;
    text.lines()
        .map(|raw| {
            let line = raw.trim();
            if line.starts_with("```") {
                fenced = !fenced;
                return Line::Text("");
            }
            if fenced {
                return Line::Text(line);
            }
            if line.is_empty() {
                return Line::Blank;
            }
            let level = line.bytes().take_while(|b| *b == b'#').count();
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

/// Whether a heading or a rule says to ask the owner.
fn says_ask(words: &str) -> bool {
    let low = words.to_lowercase();
    let mut w = low.split(|c: char| !c.is_alphanumeric() && c != '\'');
    let asks = w.any(|w| w == "ask");
    asks && !["never ask", "don't ask", "no need to ask"]
        .iter()
        .any(|n| low.contains(n))
}

/// The rules in a file's `text`, but for the one that is [`RETIRED`].
pub fn parse(text: &str) -> Vec<Rule> {
    let mut out: Vec<Rule> = Vec::new();
    let (mut section, mut project) = (String::new(), None);
    let mut open = false;
    for (n, line) in lines_of(text).into_iter().enumerate() {
        match line {
            Line::Heading(level, h) => {
                open = false;
                if level <= 2 {
                    section = h.to_owned();
                    project = None;
                } else {
                    project = Some(h.to_owned());
                }
            }
            Line::Item(item) => {
                open = true;
                out.push(Rule {
                    section: section.clone(),
                    project: project.clone(),
                    text: item.to_owned(),
                    standing: false,
                    lines: n..n + 1,
                });
            }
            Line::Text(more) => {
                if let Some(r) = out.last_mut().filter(|_| open) {
                    r.text = format!("{} {more}", r.text).trim().to_owned();
                    r.lines.end = n + 1;
                }
            }
            Line::Blank => open = false,
        }
    }
    out.retain(|r| !r.is(RETIRED));
    for r in &mut out {
        r.standing = !says_ask(&r.section)
            && !r.project.as_deref().is_some_and(says_ask)
            && !says_ask(&r.text)
            && grounds::names_something(&r.text);
    }
    out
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
    // The line after the last one with something on it, before the next heading of its level.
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
            (Some(h), _) => (end(h, 3), format!("- {rule}\n")),
            (None, Some(h)) => (end(h, 2), format!("\n### {p}\n- {rule}\n")),
            (None, None) => (
                lines.len(),
                format!("\n## {PER_PROJECT}\n### {p}\n- {rule}\n"),
            ),
        },
        None => {
            let name = if always_ask { ALWAYS_ASK } else { NEVER_ASK };
            match find(2, name) {
                Some(h) => (end(h, 2), format!("- {rule}\n")),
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
fn checked(rule: &str) -> Result<String, String> {
    let rule = rule.trim();
    let rule = rule.strip_prefix("- ").unwrap_or(rule).trim();
    if !rule.chars().any(char::is_alphanumeric) {
        return Err("the rule is empty".into());
    }
    if rule.chars().any(char::is_control) {
        return Err("a rule is one line".into());
    }
    if rule.chars().count() > RULE_MAX {
        return Err(format!("a rule is at most {RULE_MAX} characters"));
    }
    if rule.starts_with('#') || rule.starts_with("```") {
        return Err("a rule can't start with # or ```: it would be read as something else".into());
    }
    if grounds::is_whole(RETIRED, rule) {
        return Err(
            "a session's own recommendation is never a reason to answer: \
                    that rule is not followed"
                .into(),
        );
    }
    Ok(rule.to_owned())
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

    /// Change the file's text by `f`, unless someone else is changing it, and read it again.
    fn edit(&mut self, f: impl Fn(&str) -> String) -> Result<bool> {
        let done = guarded_patch(&self.path, 0o600, 3, |now| {
            let now = std::str::from_utf8(now.unwrap_or_default())?;
            Ok(Patch::Write(f(now).into_bytes()))
        })
        .with_context(|| format!("writing {}", self.path.display()))?;
        if done == WriteOutcome::GaveUp {
            bail!("{} keeps changing", self.path.display());
        }
        self.reload()?;
        Ok(done == WriteOutcome::Written)
    }

    /// Take the [`RETIRED`] starting rule out of the file, when it stands there as it was seeded.
    /// Everything else stays as it is.
    pub fn retire(&mut self) -> Result<bool> {
        if without_retired(&self.text) == self.text {
            return Ok(false);
        }
        self.edit(without_retired)
    }

    /// Add `rule`: to `project`'s own rules, else to the always-ask or the never-ask list. The
    /// inner error says why it was refused.
    pub fn add(
        &mut self,
        rule: &str,
        project: Option<&str>,
        always_ask: bool,
    ) -> Result<Result<Rule, String>> {
        self.refresh()?;
        let rule = match checked(rule) {
            Ok(r) => r,
            Err(why) => return Ok(Err(why)),
        };
        if project.is_some_and(|p| {
            p.contains(char::is_whitespace) || p.contains(char::is_control) || p.starts_with('#')
        }) {
            return Ok(Err("name the project as owner/repo".into()));
        }
        let there = |r: &Rule| r.project.as_deref() == project && r.is(&rule);
        if self.list().iter().any(there) {
            return Ok(Err("that rule is there already".into()));
        }
        self.edit(|now| with_rule(now, &rule, project, always_ask))?;
        match self.list().into_iter().find(there) {
            Some(r) => Ok(Ok(r)),
            None => bail!("the rule did not reach {}", self.path.display()),
        }
    }

    /// Remove the rule that says `rule`, word for word; of `project`'s own when it is named.
    pub fn remove(&mut self, rule: &str, project: Option<&str>) -> Result<Result<Rule, String>> {
        self.refresh()?;
        let there = |r: &Rule| (project.is_none() || r.project.as_deref() == project) && r.is(rule);
        let mut found = self.list().into_iter().filter(there);
        let Some(gone) = found.next() else {
            return Ok(Err("no rule says that, word for word".into()));
        };
        if found.next().is_some() {
            return Ok(Err("more than one rule says that: name its project".into()));
        }
        self.edit(|now| {
            let at = parse(now).into_iter().find(there).map(|r| r.lines);
            let lines = now.split_inclusive('\n').enumerate();
            lines
                .filter(|(n, _)| !at.as_ref().is_some_and(|r| r.contains(n)))
                .map(|(_, l)| l)
                .collect()
        })?;
        Ok(Ok(gone))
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
    fn standing_rules_are_bullets_that_dont_say_to_ask() {
        assert!(backs(SEED, "o/shop"));
        assert!(!backs(TENANT_SEED, "o/shop"));
        for no in [
            "",
            "## Always ask\n- Money.\n",
            "## Always ask me\n- Colours.\n",
            "## Never ask\n### Ask first\n- Colours.\n",
            "## Never ask\n- Always ask before a new page.\n",
            "## Never ask\nPaint it blue.\n",
            "## Never ask\n- Small follow-ups.\n",
            "## Never ask\n```\n- Paint it blue.\n```\n",
        ] {
            assert!(!backs(no, "o/shop"), "{no}");
        }
        assert!(backs("* Re-arm CI watches.\n", "o/shop"));
        let scoped = format!("{TENANT_SEED}\n### o/shop\n- Paint it blue.\n");
        assert!(backs(&scoped, "o/shop"));
        assert!(!backs(&scoped, "o/other"), "another project's rule");
        assert!(!backs(&scoped.replace("o/shop", "shop"), "o/shop"));
        assert!(backs(
            "## Never ask\n### Colours\n- Paint it blue.\n",
            "o/shop"
        ));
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
        assert!(r.retire().unwrap());
        // Only that line went.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{mine}- Last")
        );
        assert!(!r.retire().unwrap());
        assert!(!r.refresh().unwrap());
    }

    #[test]
    fn rules_are_added_where_they_belong_and_removed_word_for_word() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("rules/work.md");
        let mut r = Rules::load_or_seed(d.path(), "work", false).unwrap();
        let add = |r: &mut Rules, t: &str, p: Option<&str>, ask: bool| r.add(t, p, ask).unwrap();
        assert_eq!(
            add(&mut r, " - Paint it blue. ", None, false).unwrap().text,
            "Paint it blue."
        );
        assert!(!add(&mut r, "New pages.", None, true).unwrap().standing);
        add(&mut r, "Keep it small.", Some("o/shop"), false).unwrap();
        add(&mut r, "Use region B.", Some("o/shop"), false).unwrap();
        add(&mut r, "Use region B.", Some("o/other"), false).unwrap();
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
            assert!(r.add(bad, p, false).unwrap().is_err(), "{bad:?}");
        }
        assert!(r.add(&"a".repeat(301), None, false).unwrap().is_err());
        for (bad, p) in [
            ("Paint it", None),
            ("Use region B.", None),
            ("Paint it blue.", Some("o/shop")),
        ] {
            assert!(r.remove(bad, p).unwrap().is_err(), "{bad:?}");
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            want,
            "refused: unchanged"
        );
        r.remove("Use region B.", Some("o/shop")).unwrap().unwrap();
        r.remove("Paint it blue.", None).unwrap().unwrap();
        let left = want
            .replace("- Paint it blue.\n", "")
            .replacen("- Use region B.\n", "", 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), left);
        // An empty file is the owner's choice; a rule still finds a place in it.
        std::fs::write(&path, "").unwrap();
        add(&mut r, "Keep it small.", Some("o/shop"), false).unwrap();
        add(&mut r, "Paint it blue.", None, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## Per project\n### o/shop\n- Keep it small.\n\n## Never ask\n- Paint it blue.\n"
        );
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
