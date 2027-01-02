//! What a machine has of what an assistant needs there, said before one is started, and the trust that its
//! owner then gives its folder ([`Prepare`](crate::fleet::proto::Prepare)).

use std::path::Path;

use anyhow::bail;

use super::{clone, share, sync, trust};
use crate::fleet::claude::{pr_status, scan};
use crate::fleet::proto::SetupFound;
use crate::fsutil::Busy;

/// Look at `dir` (none: the repository isn't here), at what the profile in folder `profile` has, and with
/// `gh` at whether GitHub shows `project`. Changes nothing. Blocking.
pub(super) fn look(
    dir: Option<&Path>,
    project: &str,
    profile: &Path,
    home: &Path,
    state: &Path,
    gh: &Path,
) -> SetupFound {
    let signin = pr_status::profile_signin(profile);
    SetupFound {
        reaches: false,
        alone: None,
        untrusted: dir.and_then(|d| untrusted(d, profile, home, state)),
        plugin: share::plugin_installed(profile, super::runner::OWN_PLUGIN),
        github: scan::sees(gh, project, signin.as_ref()),
    }
}

/// The folder that Claude Code would have to trust for a session in `dir`, as its owner reads it. None for
/// one that the agent cloned itself: it trusts that at a start anyway.
fn untrusted(dir: &Path, profile: &Path, home: &Path, state: &Path) -> Option<String> {
    let root = sync::main_root(dir, None);
    let file = trust::claude_json(profile, home);
    let known = !trust::trusted_among(&file, std::slice::from_ref(&root)).is_empty();
    (!known && !clone::is_ours(state, dir)).then(|| trust::shown(&root, home))
}

/// Trust the repository that `dir` is in, which its owner was shown as `folder`, in one profile. It is on
/// the agent's record, so no other machine takes it over.
pub(super) fn trust(
    dir: &Path,
    folder: &str,
    profile: &Path,
    home: &Path,
    state: &Path,
    id: &str,
) -> anyhow::Result<()> {
    let root = sync::main_root(dir, None);
    let is = trust::shown(&root, home);
    if is != folder {
        bail!("the repository is in {is} now, and you were asked about {folder}: look again");
    }
    let file = trust::claude_json(profile, home);
    trust::grant(&file, state, id, &[root], Busy::WRITE)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::claude::pr_status::tests::fake_gh;
    use crate::fleet::proto::Github;

    #[test]
    fn only_the_folder_that_was_shown_is_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let (profile, state) = (home.join(".claude-work"), home.join("fleet"));
        let (shop, other) = (home.join("git/shop"), home.join("git/other"));
        for d in [&profile, &shop, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let gh = fake_gh(&home, r#"echo '{"data":{"repository":{"id":"x"}}}'"#);
        let see = |d: Option<&Path>| look(d, "acme/shop", &profile, &home, &state, &gh);
        let found = see(Some(&shop));
        assert_eq!(found.untrusted.as_deref(), Some("~/git/shop"));
        assert!(!found.plugin);
        assert_eq!(found.github, Github::Seen);
        assert_eq!(see(None).untrusted, None);

        let give = |folder: &str| trust(&shop, folder, &profile, &home, &state, "claude-work");
        assert!(give("~/git/other").is_err());
        assert!(see(Some(&shop)).untrusted.is_some(), "nothing was trusted");
        give("~/git/shop").unwrap();
        assert_eq!(see(Some(&shop)).untrusted, None);
        assert!(see(Some(&other)).untrusted.is_some());
        // It isn't passed on to other machines as the owner's own.
        let file = trust::claude_json(&profile, &home);
        let own = trust::human_trusted(&file, &state, "claude-work", std::slice::from_ref(&shop));
        assert!(own.is_empty());

        let plugins = json_file(&[("pooltime@pooltime", "user")]);
        std::fs::create_dir_all(profile.join("plugins")).unwrap();
        std::fs::write(profile.join("plugins/installed_plugins.json"), plugins).unwrap();
        assert!(see(None).plugin);
    }

    fn json_file(installed: &[(&str, &str)]) -> String {
        let all = installed.iter();
        let all = all.map(|(id, scope)| ((*id).to_owned(), serde_json::json!([{"scope": scope}])));
        let all: serde_json::Map<_, _> = all.collect();
        serde_json::json!({"version": 2, "plugins": all}).to_string()
    }

    #[test]
    fn whether_github_shows_the_project_is_told_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let sees = |body: &str| scan::sees(&fake_gh(tmp.path(), body), "acme/shop", None);
        let signed_out = "echo 'To get started, please run:  gh auth login' >&2; exit 4";
        assert_eq!(sees(signed_out), Github::SignedOut);
        let other =
            r#"echo '{"data":{"repository":null},"errors":[{"type":"NOT_FOUND"}]}'; exit 1"#;
        assert_eq!(sees(other), Github::NotSeen);
        assert_eq!(sees("exit 1"), Github::Unknown);
        let none = tmp.path().join("none");
        assert_eq!(scan::sees(&none, "acme/shop", None), Github::SignedOut);
    }
}
