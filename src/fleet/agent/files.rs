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

#[cfg(test)]
mod tests {
    use super::*;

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
