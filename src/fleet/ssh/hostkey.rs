//! The agent's SSH host key: an Ed25519 key made once beside `agent.toml`
//! (`ssh_host_ed25519_key`, 0600), whose public half every report carries so clients pin it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::ssh_key::LineEnding;
use russh::keys::PrivateKey;

use crate::fleet::agent::config::AgentConfig;

/// The key's file name in the fleet folder.
pub const FILE: &str = "ssh_host_ed25519_key";

/// Where `cfg`'s host key lives: in its fleet folder (the pinned certificate's folder).
pub fn path_for(cfg: &AgentConfig) -> PathBuf {
    cfg.cert
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(FILE)
}

/// The key at `path`, made (and written 0600, atomically) when there is none yet. A file that
/// isn't a valid key is an error, never replaced: a client pinning the old key would refuse a
/// new one anyway, and the owner should see why.
pub fn load_or_create(path: &Path) -> anyhow::Result<PrivateKey> {
    match std::fs::read(path) {
        Ok(bytes) => {
            return PrivateKey::from_openssh(&bytes)
                .with_context(|| format!("{} is not an OpenSSH private key", path.display()));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    }
    let seed: [u8; 32] = rand::random();
    let key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    let text = key
        .to_openssh(LineEnding::LF)
        .context("encoding the SSH host key")?;
    if let Some(dir) = path.parent() {
        crate::fsutil::create_private_dir(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    crate::fsutil::atomic_write(path, text.as_bytes(), 0o600)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(key)
}

/// `key`'s public half as one OpenSSH line, without a comment (`ssh-ed25519 AAAA...`).
pub fn public_line(key: &PrivateKey) -> anyhow::Result<String> {
    let mut public = key.public_key().clone();
    public.set_comment("");
    Ok(public.to_openssh()?.trim().to_owned())
}

/// Keys loaded so far, by path: reports are built every few seconds.
static LOADED: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);

/// `cfg`'s host key's public line, made on first use; `None` (logged once per try) when it
/// can't be read or made, and then the agent doesn't list the `ssh` capability.
pub fn public_for(cfg: &AgentConfig) -> Option<String> {
    if !cfg.shell.enabled {
        return None;
    }
    let path = path_for(cfg);
    let mut g = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    if let Some(line) = map.get(&path) {
        return Some(line.clone());
    }
    match load_or_create(&path).and_then(|k| public_line(&k)) {
        Ok(line) => {
            map.insert(path, line.clone());
            Some(line)
        }
        Err(e) => {
            tracing::warn!("no SSH host key, so no shells through the server: {e:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn made_once_private_and_stable() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("fleet").join(FILE);
        let a = load_or_create(&p).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let b = load_or_create(&p).unwrap();
        let (la, lb) = (public_line(&a).unwrap(), public_line(&b).unwrap());
        assert_eq!(la, lb);
        assert!(la.starts_with("ssh-ed25519 AAAA"), "{la}");
        assert_eq!(la.split(' ').count(), 2, "{la}");
    }

    #[test]
    fn a_broken_file_is_an_error_and_kept() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(FILE);
        std::fs::write(&p, "not a key").unwrap();
        assert!(load_or_create(&p).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "not a key");
    }

    #[test]
    fn off_means_no_key() {
        let d = tempfile::tempdir().unwrap();
        let mut cfg = AgentConfig::new(
            "https://127.0.0.1:1".into(),
            "t".into(),
            "m".into(),
            d.path().join("server.pem"),
        );
        cfg.shell.enabled = false;
        assert!(public_for(&cfg).is_none());
        assert!(!d.path().join(FILE).exists());
        cfg.shell.enabled = true;
        assert!(public_for(&cfg).unwrap().starts_with("ssh-ed25519 "));
        assert!(d.path().join(FILE).exists());
    }
}
