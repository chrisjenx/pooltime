//! Rules both ends of config sync share: which bundle paths exist, which secret names are allowed,
//! and how content is hashed. The server store is `server::sync`, the agent's side `agent::sync`.

use base64::Engine as _;
use sha2::{Digest, Sha256};

/// The largest bundle file either end takes.
pub const MAX_FILE_BYTES: usize = 1 << 20;

/// Top folders of a bundle.
pub const TOP_DIRS: &[&str] = &["config", "mcp", "memory", "repos", "machines"];

/// Whether `path` can name a bundle file: relative, `/`-separated, under one of [`TOP_DIRS`],
/// with no empty, `.` or `..` component, no backslash or control character, at most 512 bytes.
pub fn valid_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 512 || path.starts_with('/') {
        return false;
    }
    if path.chars().any(|c| c.is_control() || c == '\\') {
        return false;
    }
    let mut parts = path.split('/');
    let Some(top) = parts.next() else {
        return false;
    };
    if !TOP_DIRS.contains(&top) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    !rest.is_empty()
        && rest
            .iter()
            .all(|p| !p.is_empty() && *p != "." && *p != "..")
}

/// The machine whose own folder (`machines/<name>/…`) `path` is in, if it is in one.
pub fn machine_of(path: &str) -> Option<&str> {
    path.strip_prefix("machines/")?.split('/').next()
}

/// Whether `id` can be a profile id in a sync URL: what `connect` derives from a settings dir
/// (`claude-personal`, `default`), letters, digits, `.`, `_` and `-`, not starting with `.`.
pub fn valid_profile(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Environment names the secret store refuses: the pool's own endpoint and key, which stay
/// whatever `join` or `connect` wrote on each machine.
pub fn reserved_secret(name: &str) -> bool {
    crate::fleet::agent::share::CREDENTIAL_KEYS
        .iter()
        .filter_map(|k| k.strip_prefix("env."))
        .any(|k| k == name)
}

/// Whether `name` can be a secret: an environment variable name (`[A-Z_][A-Z0-9_]*`, at most 128
/// bytes) that isn't [`reserved_secret`].
pub fn valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && !reserved_secret(name)
}

pub fn sha256_hex(body: &[u8]) -> String {
    hex::encode(Sha256::digest(body))
}

pub fn encode(body: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(body)
}

pub fn decode(body: &str) -> anyhow::Result<Vec<u8>> {
    Ok(base64::engine::general_purpose::STANDARD.decode(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_paths_stay_inside_the_bundle() {
        for ok in [
            "config/settings.json",
            "config/skills/tidy/SKILL.md",
            "memory/git__github.com__acme__app/MEMORY.md",
            "machines/mini-1/marketplaces.json",
            "mcp/servers.json",
        ] {
            assert!(valid_path(ok), "{ok}");
        }
        for bad in [
            "",
            "/config/x",
            "config",
            "config/",
            "config//x",
            "config/../x",
            "config/./x",
            "other/x",
            "config/a\\b",
            "config/a\nb",
        ] {
            assert!(!valid_path(bad), "{bad:?}");
        }
        assert_eq!(machine_of("machines/mini-1/x.json"), Some("mini-1"));
        assert_eq!(machine_of("config/x"), None);
    }

    #[test]
    fn secret_names_are_env_names_and_never_the_pool_key() {
        assert!(valid_secret_name("GITHUB_PERSONAL_ACCESS_TOKEN"));
        assert!(valid_secret_name("_X1"));
        for bad in [
            "",
            "lower",
            "1ABC",
            "A-B",
            "A B",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert!(!valid_secret_name(bad), "{bad}");
        }
        assert!(valid_profile("claude-personal"));
        assert!(!valid_profile(".claude"));
        assert!(!valid_profile("a/b"));
    }
}
