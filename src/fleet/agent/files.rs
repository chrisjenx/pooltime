//! Files a view asks for (a screenshot or mock a session points at): only from under the
//! machine's repos, repo roots and temp dirs, never its home at large.

use std::path::{Path, PathBuf};

use super::config::{expand_home, AgentConfig};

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

/// The content of the regular file at `path` when it lies under one of `roots` (symlinks
/// resolved on both sides) and is at most [`MAX_FILE`].
pub fn read(roots: &[PathBuf], path: &str) -> Result<Vec<u8>, String> {
    let refuse = || format!("{path} is not under this machine's repos or temp folders");
    let real = Path::new(path)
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

/// Paths (relative to `dir`, which must lie under one of `roots`) whose path contains `query`
/// (case-insensitive), shortest first: git's tracked and untracked-but-not-ignored files, or a
/// capped walk outside a repo.
pub fn list(roots: &[PathBuf], dir: &str, query: &str) -> Result<Vec<String>, String> {
    let real = Path::new(dir)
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
}
