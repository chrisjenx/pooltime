//! The git checkouts of a machine whose worktrees the cleanup looks after beside the listed
//! ones (`--repo`): those in the repo and clone folders, a few levels deep, and those a session
//! works in or Claude Code was used in before, wherever they are. Only finds them; the rules for removing are the same for all.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// How far below a repo folder a checkout is looked for (`~/git/<group>/<team>/<app>` is 3).
const DEPTH: usize = 4;
/// Folders one search opens at most.
const MAX_DIRS: usize = 10_000;

/// The main checkouts below `roots` and around `cwds`, each once (by its resolved path) and
/// named by its folder. Blocking.
pub fn find(roots: &[PathBuf], cwds: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for root in roots {
        walk(root, &mut found);
    }
    found.extend(cwds.iter().filter_map(|c| main_checkout(c)));
    let mut seen = BTreeSet::new();
    found
        .into_iter()
        .filter(|p| p.canonicalize().is_ok_and(|real| seen.insert(real)))
        .filter_map(|p| Some((p.file_name()?.to_str()?.to_owned(), p)))
        .collect()
}

/// The folders Claude Code was ever used in, by the profiles in `home` and the `served` ones: a
/// project far from the repo and clone folders is found by them once no session works there any
/// more. Not in places where only looking may hang (another volume, which can be a dead network
/// one) or ask the user for leave (macOS guards some folders of theirs).
pub fn used(home: &Path, served: &[PathBuf]) -> Vec<PathBuf> {
    let others = super::claims::unserved(home, served).unwrap_or_default();
    let mut out: Vec<PathBuf> = (served.iter().chain(&others))
        .filter_map(|dir| {
            let profile = crate::claude_code::Profile::from_dir(dir, home);
            crate::claude_code::read_top_key(&profile.claude_json, "projects")
        })
        .filter_map(|v| Some(v.as_object()?.keys().map(PathBuf::from).collect::<Vec<_>>()))
        .flatten()
        .filter(|p| may_look(p, home))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn may_look(path: &Path, home: &Path) -> bool {
    const GUARDED: [&str; 7] = [
        "Desktop",
        "Documents",
        "Downloads",
        "Library",
        "Movies",
        "Music",
        "Pictures",
    ];
    const VOLUMES: [&str; 6] = [
        "/Volumes",
        "/Network",
        "/net",
        "/mnt",
        "/media",
        "/run/media",
    ];
    path.is_absolute()
        && !GUARDED.iter().any(|g| path.starts_with(home.join(g)))
        && !VOLUMES.iter().any(|v| path.starts_with(v))
}

/// Checkouts below `root`: links aren't followed, hidden folders and what lies inside a
/// checkout are left out.
fn walk(root: &Path, found: &mut Vec<PathBuf>) {
    let mut left = MAX_DIRS;
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0)]);
    while let Some((dir, depth)) = queue.pop_front() {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            found.push(dir);
            continue;
        }
        // A `.git` file: a worktree or submodule, never a main checkout.
        if depth == DEPTH || dot_git.exists() {
            continue;
        }
        if left == 0 {
            tracing::debug!(root = %root.display(), "too many folders to look for projects in");
            return;
        }
        left -= 1;
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name();
            let skip = name
                .to_str()
                .is_none_or(|n| n.starts_with('.') || n == "node_modules");
            if !skip && e.file_type().is_ok_and(|t| t.is_dir()) {
                queue.push_back((e.path(), depth + 1));
            }
        }
    }
}

/// The main checkout that `cwd` (or, once that is gone, the nearest folder above it) is in: for
/// one in a linked worktree, the checkout the worktree belongs to.
fn main_checkout(cwd: &Path) -> Option<PathBuf> {
    if !cwd.is_absolute() {
        return None;
    }
    let top = cwd.ancestors().find(|d| d.join(".git").exists())?;
    let dot_git = top.join(".git");
    if dot_git.is_dir() {
        return Some(top.to_path_buf());
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir = top.join(text.trim().strip_prefix("gitdir:")?.trim());
    // `<main>/.git/worktrees/<name>`
    let common = gitdir.parent()?.parent()?;
    let linked = gitdir.parent()?.file_name()? == "worktrees" && common.file_name()? == ".git";
    (linked && common.is_dir())
        .then(|| common.parent().map(Path::to_path_buf))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout(p: &Path) {
        std::fs::create_dir_all(p.join(".git")).unwrap();
    }

    #[test]
    fn checkouts_are_found_a_few_levels_deep_and_each_once() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        checkout(&root.join("app"));
        checkout(&root.join("group/app"));
        checkout(&root.join("a/b/c/deep"));
        checkout(&root.join("a/b/c/d/too-deep"));
        checkout(&root.join(".hidden/x"));
        checkout(&root.join("web/node_modules/pkg"));
        checkout(&root.join("app/vendor/inner"));
        std::fs::create_dir_all(root.join("linked")).unwrap();
        std::fs::write(root.join("linked/.git"), "gitdir: /x/.git/worktrees/linked").unwrap();
        std::os::unix::fs::symlink(root.join("app"), root.join("zz-link")).unwrap();
        let mut got = find(&[root.clone(), root.join("group")], &[root.join("app/src")]);
        got.sort_by(|a, b| a.1.cmp(&b.1));
        // Two projects of one name are both there.
        assert_eq!(
            got,
            [
                ("deep".to_owned(), root.join("a/b/c/deep")),
                ("app".to_owned(), root.join("app")),
                ("app".to_owned(), root.join("group/app")),
            ]
        );
    }

    #[test]
    fn projects_claude_code_was_used_in_are_known_without_a_session() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let put = |rel: &str, dirs: &[PathBuf]| {
            let path = home.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let all: serde_json::Map<_, _> = dirs
                .iter()
                .map(|d| (d.to_string_lossy().into_owned(), serde_json::json!({})))
                .collect();
            std::fs::write(path, serde_json::json!({ "projects": all }).to_string()).unwrap();
        };
        let far = home.join("far/away/app");
        checkout(&far);
        let guarded = home.join("Documents/app");
        put(
            ".claude-work/.claude.json",
            &[far.join("src/gone"), guarded, "rel".into()],
        );
        std::fs::create_dir(home.join(".claude")).unwrap();
        put(
            ".claude.json",
            &["/Volumes/old/app".into(), home.join("mine")],
        );
        put(
            "elsewhere/.claude.json",
            &[home.join("mine"), home.join("other")],
        );
        let used = used(&home, &[home.join("elsewhere")]);
        assert_eq!(
            used,
            [far.join("src/gone"), home.join("mine"), home.join("other")]
        );
        assert_eq!(find(&[], &used), [("app".to_owned(), far)]);
    }

    #[test]
    fn a_sessions_folder_leads_to_the_main_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let main = root.join("far/away/app");
        checkout(&main);
        std::fs::create_dir_all(main.join(".git/worktrees/w")).unwrap();
        let wt = root.join("elsewhere/w");
        std::fs::create_dir_all(wt.join("src")).unwrap();
        let gitdir = main.join(".git/worktrees/w");
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        for cwd in [
            main.join("src/gone"),
            wt.join("src"),
            // Its worktree was removed: the checkout around it is still known.
            main.join(".claude/worktrees/removed/src"),
        ] {
            assert_eq!(main_checkout(&cwd), Some(main.clone()), "{}", cwd.display());
        }
        // A submodule's `.git` file, and no checkout at all.
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../far/away/app/.git/modules/sub").unwrap();
        assert_eq!(main_checkout(&sub), None);
        assert_eq!(main_checkout(&root.join("none")), None);
        assert_eq!(main_checkout(Path::new("relative")), None);
    }
}
