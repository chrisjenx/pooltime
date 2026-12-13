//! Files a view asks for (a screenshot or mock a session points at): only from under the
//! machine's repos, repo roots, temp dirs and its sessions' own job and working folders, never its
//! home or Claude config dir at large.

use std::path::{Path, PathBuf};

use super::config::{expand_home, AgentConfig};
use crate::fleet::claude::jobfiles::job_path;

/// The largest file sent back.
pub const MAX_FILE: u64 = 25 << 20;

/// Folders files may come from, as configured (resolved when read).
pub fn roots(cfg: &AgentConfig) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = cfg.all_repos().values().map(|p| expand_home(p)).collect();
    roots.extend(cfg.repo_roots.iter().map(|r| expand_home(r)));
    roots.push(std::env::temp_dir());
    roots.push(PathBuf::from("/tmp"));
    roots
}

/// The job folders (`<config dir>/jobs/<id>/`, resolved) of `job_ids` in `config_dir`, where
/// Claude Code background sessions keep their scratch files (`$CLAUDE_JOB_DIR`). Only a real
/// folder directly in that `jobs/` counts: an invalid id, a missing folder, or one that is a
/// symlink elsewhere (or would contain the config dir itself) is left out. Nothing else in the
/// config dir is ever a root.
pub fn job_roots<'a>(
    config_dir: &Path,
    job_ids: impl IntoIterator<Item = &'a str>,
) -> Vec<PathBuf> {
    let (Ok(config), Ok(jobs)) = (
        config_dir.canonicalize(),
        config_dir.join("jobs").canonicalize(),
    ) else {
        return Vec::new();
    };
    job_ids
        .into_iter()
        .filter_map(|id| {
            let real = job_path(config_dir, id)?.canonicalize().ok()?;
            let direct = real.parent() == Some(jobs.as_path())
                && real.file_name() == Some(std::ffi::OsStr::new(id));
            (direct && real.is_dir() && !config.starts_with(&real)).then_some(real)
        })
        .collect()
}

/// The working folders (resolved) of the sessions this machine reports now (`cwd`, and the
/// folder each was started in), where a session writes its mocks and designs. A folder that is
/// `/`, `home` or one of its ancestors, or that is inside or contains one of `protected` (the
/// Claude config dir, pooltime's own folders) is left out, as is anything when `home` is unknown.
/// Symlinks are resolved before those checks.
pub fn session_roots<'a>(
    folders: impl IntoIterator<Item = &'a str>,
    home: Option<&Path>,
    protected: &[PathBuf],
) -> Vec<PathBuf> {
    let Some(home) = home else {
        return Vec::new();
    };
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let protected: Vec<PathBuf> = protected
        .iter()
        .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
        .collect();
    let mut out: Vec<PathBuf> = Vec::new();
    for folder in folders {
        if folder.is_empty() || !Path::new(folder).is_absolute() {
            continue;
        }
        let Ok(real) = Path::new(folder).canonicalize() else {
            continue;
        };
        let safe = real.is_dir()
            && real.parent().is_some()
            && !home.starts_with(&real)
            && !protected
                .iter()
                .any(|p| real.starts_with(p) || p.starts_with(&real));
        if safe && !out.contains(&real) {
            out.push(real);
        }
    }
    out
}

/// `path` with a leading `~` (alone or as `~/…`) replaced by `home`: transcripts show paths that
/// way, and a view can't know this machine's home.
fn expand_tilde(path: &str, home: Option<&Path>) -> PathBuf {
    match (path, home) {
        ("~", Some(home)) => home.to_path_buf(),
        (p, Some(home)) if p.starts_with("~/") => home.join(&p[2..]),
        (p, _) => PathBuf::from(p),
    }
}

/// The content of the regular file at `path` (`~/…` meaning this machine's home) when it lies
/// under one of `roots` (symlinks resolved on both sides) and is at most [`MAX_FILE`].
pub fn read(roots: &[PathBuf], path: &str) -> Result<Vec<u8>, String> {
    read_in(roots, path, crate::config::home_dir().as_deref())
}

fn read_in(roots: &[PathBuf], path: &str, home: Option<&Path>) -> Result<Vec<u8>, String> {
    let refuse =
        || format!("{path} is not under this machine's repos, temp folders or session job folders");
    let real = expand_tilde(path, home)
        .canonicalize()
        .map_err(|_| format!("no file at {path}"))?;
    let allowed = roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .any(|r| real.starts_with(&r));
    if !allowed {
        return Err(refuse());
    }
    let meta = std::fs::metadata(&real).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{path} is not a file"));
    }
    if meta.len() > MAX_FILE {
        return Err(format!(
            "{path} is {} MiB; the limit is {} MiB",
            meta.len() >> 20,
            MAX_FILE >> 20
        ));
    }
    std::fs::read(&real).map_err(|e| e.to_string())
}

/// Most paths [`list`] returns.
pub const MAX_LISTED: usize = 200;
/// Most paths looked at in one listing.
const MAX_SCANNED: usize = 50_000;

/// Paths (relative to `dir`, which must lie under one of `roots`; `~/…` meaning this machine's
/// home) whose path contains `query` (case-insensitive), shortest first: git's tracked and
/// untracked-but-not-ignored files, or a capped walk outside a repo.
pub fn list(roots: &[PathBuf], dir: &str, query: &str) -> Result<Vec<String>, String> {
    list_in(roots, dir, query, crate::config::home_dir().as_deref())
}

fn list_in(
    roots: &[PathBuf],
    dir: &str,
    query: &str,
    home: Option<&Path>,
) -> Result<Vec<String>, String> {
    let real = expand_tilde(dir, home)
        .canonicalize()
        .map_err(|_| format!("no folder at {dir}"))?;
    let allowed = roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .any(|r| real.starts_with(&r));
    if !allowed || !real.is_dir() {
        return Err(format!("{dir} is not under this machine's repos"));
    }
    let all = git_files(&real).unwrap_or_else(|| walk(&real));
    let q = query.to_lowercase();
    let mut hits: Vec<String> = all
        .into_iter()
        .filter(|p| p.to_lowercase().contains(&q))
        .collect();
    hits.sort_by(|a, b| (a.len(), a).cmp(&(b.len(), b)));
    hits.truncate(MAX_LISTED);
    Ok(hits)
}

fn git_files(dir: &Path) -> Option<Vec<String>> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["ls-files", "--cached", "--others", "--exclude-standard"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .take(MAX_SCANNED)
            .map(str::to_owned)
            .collect()
    })
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            if out.len() >= MAX_SCANNED {
                return out;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            let p = e.path();
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(p),
                Ok(t) if t.is_file() => {
                    if let Ok(rel) = p.strip_prefix(dir) {
                        out.push(rel.to_string_lossy().into_owned());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_matching_files_under_a_root_only() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir_all(repo.join("src/auth")).unwrap();
        std::fs::create_dir_all(repo.join("node_modules/x")).unwrap();
        std::fs::write(repo.join("src/auth/redirect.rs"), b"").unwrap();
        std::fs::write(repo.join("src/main.rs"), b"").unwrap();
        std::fs::write(repo.join("node_modules/x/redirect.js"), b"").unwrap();
        let roots = vec![repo.clone()];
        let got = list(&roots, repo.to_str().unwrap(), "REDIR").unwrap();
        assert_eq!(got, ["src/auth/redirect.rs"]);
        assert_eq!(list(&roots, repo.to_str().unwrap(), "").unwrap().len(), 2);
        assert!(list(&roots, d.path().to_str().unwrap(), "").is_err());
    }

    #[test]
    fn only_files_under_a_root_are_read() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path().join("repo");
        std::fs::create_dir_all(repo.join("build")).unwrap();
        std::fs::write(repo.join("build/shot.png"), b"png").unwrap();
        let secret = d.path().join("secret.txt");
        std::fs::write(&secret, b"no").unwrap();
        let roots = vec![repo.clone()];
        let p = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(
            read(&roots, &p(&repo.join("build/shot.png"))).unwrap(),
            b"png"
        );
        assert!(read(&roots, &p(&secret)).is_err());
        assert!(read(&roots, &p(&repo.join("build/../../secret.txt"))).is_err());
        assert!(read(&roots, &p(&repo.join("build"))).is_err());
        std::os::unix::fs::symlink(&secret, repo.join("link")).unwrap();
        assert!(read(&roots, &p(&repo.join("link"))).is_err());
    }

    /// A config dir with a current job `cur` (holding `tmp/shot.png`), a stale job `old`, and
    /// credentials and settings at its top.
    fn config_dir() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("claude");
        for id in ["cur", "old"] {
            std::fs::create_dir_all(cfg.join("jobs").join(id).join("tmp")).unwrap();
            std::fs::write(cfg.join("jobs").join(id).join("tmp/shot.png"), b"png").unwrap();
        }
        std::fs::write(cfg.join(".credentials.json"), b"secret").unwrap();
        std::fs::write(cfg.join("settings.json"), b"{}").unwrap();
        (d, cfg)
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn a_current_sessions_job_folder_is_read() {
        let (_d, cfg) = config_dir();
        let roots = job_roots(&cfg, ["cur"]);
        let shot = cfg.join("jobs/cur/tmp/shot.png");
        assert_eq!(read(&roots, &s(&shot)).unwrap(), b"png");
    }

    #[test]
    fn a_stale_or_unknown_job_is_refused() {
        let (_d, cfg) = config_dir();
        let roots = job_roots(&cfg, ["cur", "gone", "../jobs/old", ""]);
        assert_eq!(roots.len(), 1);
        let err = read(&roots, &s(&cfg.join("jobs/old/tmp/shot.png"))).unwrap_err();
        assert!(
            err.ends_with("is not under this machine's repos, temp folders or session job folders")
        );
        // `jobs/` itself is never a root.
        assert!(read(&roots, &s(&cfg.join("jobs"))).is_err());
    }

    #[test]
    fn nothing_else_in_the_config_dir_is_read() {
        let (_d, cfg) = config_dir();
        let roots = job_roots(&cfg, ["cur"]);
        assert!(read(&roots, &s(&cfg.join(".credentials.json"))).is_err());
        assert!(read(&roots, &s(&cfg.join("settings.json"))).is_err());
        let escape = cfg.join("jobs/cur/../../.credentials.json");
        assert!(read(&roots, &s(&escape)).is_err());
        let escape = cfg.join("jobs/cur/tmp/../../old/tmp/shot.png");
        assert!(read(&roots, &s(&escape)).is_err());
    }

    #[test]
    fn a_symlink_out_of_a_job_folder_is_refused() {
        let (_d, cfg) = config_dir();
        let job = cfg.join("jobs/cur");
        std::os::unix::fs::symlink(cfg.join(".credentials.json"), job.join("tmp/creds")).unwrap();
        std::os::unix::fs::symlink(&cfg, job.join("tmp/up")).unwrap();
        let roots = job_roots(&cfg, ["cur"]);
        assert!(read(&roots, &s(&job.join("tmp/creds"))).is_err());
        assert!(read(&roots, &s(&job.join("tmp/up/settings.json"))).is_err());
    }

    #[test]
    fn a_job_folder_that_links_elsewhere_is_not_a_root() {
        let (_d, cfg) = config_dir();
        std::os::unix::fs::symlink(&cfg, cfg.join("jobs/home")).unwrap();
        std::os::unix::fs::symlink(cfg.join("jobs/cur"), cfg.join("jobs/alias")).unwrap();
        assert!(job_roots(&cfg, ["home", "alias"]).is_empty());
        let roots = job_roots(&cfg, ["home"]);
        assert!(read(&roots, &s(&cfg.join("jobs/home/.credentials.json"))).is_err());
    }

    #[test]
    fn a_tilde_path_means_this_machines_home() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let repo = home.join("src/app");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("mock.html"), b"<p>").unwrap();
        std::fs::write(home.join("notes.txt"), b"no").unwrap();
        let roots = vec![repo.clone()];
        let h = Some(home.as_path());
        assert_eq!(read_in(&roots, "~/src/app/mock.html", h).unwrap(), b"<p>");
        // The same root checks apply afterwards.
        let err = read_in(&roots, "~/notes.txt", h).unwrap_err();
        assert!(err.starts_with("~/notes.txt is not under"));
        assert!(read_in(&roots, "~/src/app/../../notes.txt", h).is_err());
        assert!(read_in(&roots, "~", h).is_err());
        // Only a leading `~/` or a bare `~` is expanded.
        assert!(read_in(&roots, "~src/app/mock.html", h).is_err());
        assert!(read_in(&roots, "~/src/app/mock.html", None).is_err());
        assert_eq!(
            list_in(&roots, "~/src/app", "mock", h).unwrap(),
            ["mock.html"]
        );
        assert_eq!(expand_tilde("~", h), home);
        assert_eq!(expand_tilde("/x/~/y", h), PathBuf::from("/x/~/y"));
    }

    /// A home holding a project folder, a Claude config dir and pooltime's own folder.
    fn home_dir() -> (tempfile::TempDir, PathBuf, Vec<PathBuf>) {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        for sub in ["src/app/design", ".claude/projects", ".pooltime/fleet"] {
            std::fs::create_dir_all(home.join(sub)).unwrap();
        }
        let protected = vec![home.join(".claude"), home.join(".pooltime")];
        (d, home, protected)
    }

    #[test]
    fn a_sessions_project_folder_is_a_root() {
        let (_d, home, protected) = home_dir();
        let app = home.join("src/app");
        std::fs::write(app.join("design/mock.html"), b"<p>").unwrap();
        let (cwd, project) = (s(&app.join("design")), s(&app));
        let roots = session_roots([cwd.as_str(), project.as_str()], Some(&home), &protected);
        assert_eq!(roots.len(), 2);
        let mock = app.join("design/mock.html");
        assert_eq!(read_in(&roots, &s(&mock), None).unwrap(), b"<p>");
        // The same folder twice is one root.
        let roots = session_roots(
            [project.as_str(), project.as_str()],
            Some(&home),
            &protected,
        );
        assert_eq!(roots.len(), 1);
    }

    #[test]
    fn home_its_ancestors_and_protected_folders_are_never_session_roots() {
        let (d, home, protected) = home_dir();
        let refused = [
            s(&home),
            s(&home.join("src/..")),
            s(d.path()),
            "/".to_owned(),
            s(&home.join(".claude")),
            s(&home.join(".claude/projects")),
            s(&home.join(".pooltime/fleet")),
            String::new(),
            "relative/dir".to_owned(),
            s(&home.join("missing")),
        ];
        for f in &refused {
            assert!(
                session_roots([f.as_str()], Some(&home), &protected).is_empty(),
                "{f} was accepted"
            );
        }
        // A folder holding the config dir (here one outside home) is refused too.
        let outside = d.path().join("cfgparent");
        std::fs::create_dir_all(outside.join("claude")).unwrap();
        let prot = vec![outside.join("claude")];
        assert!(session_roots([s(&outside).as_str()], Some(&home), &prot).is_empty());
        // Without a known home nothing is accepted.
        let app = s(&home.join("src/app"));
        assert!(session_roots([app.as_str()], None, &protected).is_empty());
    }

    #[test]
    fn a_symlink_to_home_or_the_config_dir_is_not_a_session_root() {
        let (_d, home, protected) = home_dir();
        let app = home.join("src/app");
        std::os::unix::fs::symlink(&home, app.join("up")).unwrap();
        std::os::unix::fs::symlink(home.join(".claude"), app.join("cfg")).unwrap();
        std::os::unix::fs::symlink(&app, home.join("app-link")).unwrap();
        for f in [app.join("up"), app.join("cfg"), app.join("design/../up")] {
            assert!(session_roots([s(&f).as_str()], Some(&home), &protected).is_empty());
        }
        // A link to a normal folder counts as the folder it points at.
        let roots = session_roots(
            [s(&home.join("app-link")).as_str()],
            Some(&home),
            &protected,
        );
        assert_eq!(roots, [app.canonicalize().unwrap()]);
    }
}
