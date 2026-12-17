//! The owner's standing rules, one markdown file per profile (`<dir>/rules/<profile>.md`), plus
//! the hard limits that live in code. Each profile is its own tenant: the personal starting rules
//! seed only the pooled profile's file, any other profile starts with the always-ask list alone.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};

use crate::config::ProfilePolicy;
use crate::fsutil::atomic_write;

/// Starting rules for the pooled profile.
pub const SEED: &str = "\
## Never ask
- Merge my own PRs on personal repos once CI is green.
- pooltime releases.
- Push commits that have been reviewed.
- Re-arm CI and merge-queue watches.
- Apply the session's own recommendation when it isn't marked ask-first.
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

/// Whether `text` holds a standing rule the judge could cite: a list item (`- ` or `* `) outside
/// the `## Always ask` section. The tenant seed has none; a judge's claim that it cited a rule is
/// then not believed.
pub fn has_standing(text: &str) -> bool {
    let mut always_ask = false;
    text.lines().map(str::trim).any(|line| {
        if let Some(heading) = line.strip_prefix("## ") {
            always_ask = heading.trim().eq_ignore_ascii_case("always ask");
            return false;
        }
        !always_ask && (line.starts_with("- ") || line.starts_with("* "))
    })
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

    /// Whether the file has a standing rule ([`has_standing`]).
    pub fn has_standing(&self) -> bool {
        has_standing(&self.text)
    }

    /// The file's text followed by the hard limits.
    pub fn for_judge(&self) -> String {
        let sep = if self.text.is_empty() || self.text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        format!("{}{sep}\n{HARD_LIMITS}", self.text)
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

    #[test]
    fn standing_rules_are_bullets_outside_always_ask() {
        assert!(has_standing(SEED));
        assert!(!has_standing(TENANT_SEED));
        assert!(!has_standing(""));
        assert!(!has_standing("## Always ask\n- Money.\n"));
        assert!(has_standing(&format!(
            "{TENANT_SEED}\n### o/shop\n- Merge green PRs.\n"
        )));
        assert!(has_standing("* Re-arm CI watches.\n"));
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
