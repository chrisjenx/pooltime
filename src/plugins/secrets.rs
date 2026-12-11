//! Secrets by reference (D9): resolved on demand, never logged, and masked out of plugin logs.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use anyhow::{bail, Context};

use super::config::SecretRef;

/// A secret value. `Debug` and `Display` never print it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// `~/x` under `$HOME`.
fn expand(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), crate::config::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// The value behind `r` (blocking: reads a file or runs `security`).
pub fn resolve(r: &SecretRef) -> anyhow::Result<Secret> {
    match r {
        SecretRef::File(f) => read_file(f),
        SecretRef::Keychain { service, account } => keychain(service, account),
    }
}

fn read_file(f: &str) -> anyhow::Result<Secret> {
    let path = expand(f);
    let meta = std::fs::metadata(&path).with_context(|| format!("no secret file at {f}"))?;
    if !meta.is_file() {
        bail!("{f} is not a file");
    }
    if meta.permissions().mode() & 0o077 != 0 {
        bail!("{f} can be read by other users: `chmod 600 {f}`, then retry");
    }
    let text = std::fs::read_to_string(&path).with_context(|| format!("read {f}"))?;
    let v = text.trim();
    if v.is_empty() {
        bail!("the secret file {f} is empty");
    }
    Ok(Secret(v.to_owned()))
}

/// What reads a Keychain item: `security find-generic-password -s SERVICE -a ACCOUNT -w`.
pub fn keychain_argv(service: &str, account: &str) -> Vec<String> {
    [
        "security",
        "find-generic-password",
        "-s",
        service,
        "-a",
        account,
        "-w",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn keychain(service: &str, account: &str) -> anyhow::Result<Secret> {
    if !cfg!(target_os = "macos") {
        bail!("Keychain secrets need macOS; use `{{ file = \"…\" }}` here");
    }
    let argv = keychain_argv(service, account);
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .output()
        .context("run `security`")?;
    if !out.status.success() {
        bail!("no Keychain item for service {service:?}, account {account:?}");
    }
    let v = String::from_utf8(out.stdout).context("the Keychain item is not text")?;
    let v = v.trim_end_matches(['\n', '\r']);
    if v.is_empty() {
        bail!("the Keychain item for service {service:?}, account {account:?} is empty");
    }
    Ok(Secret(v.to_owned()))
}

/// Token shapes masked out of plugin log lines (case-sensitive prefixes of a token).
const TOKEN_PREFIXES: &[&str] = &[
    "xoxb-",
    "xoxp-",
    "xapp-",
    "xoxa-",
    "sk-",
    "ghp_",
    "gho_",
    "github_pat_",
];
/// Words whose following value is masked (case-insensitive).
const KEYED: &[&str] = &["bearer ", "token=", "password="];

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+' | '/' | '=')
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// `line` with credentials replaced by `***` (the prefix is kept so the kind stays visible).
pub fn mask(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let lower = line.to_ascii_lowercase();
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let at_word_start = i == 0 || !word_char(line[..i].chars().next_back().unwrap_or(' '));
        let prefix = TOKEN_PREFIXES
            .iter()
            .find(|p| at_word_start && rest.starts_with(**p))
            .map(|p| p.len())
            .or_else(|| {
                KEYED
                    .iter()
                    .find(|k| lower[i..].starts_with(**k))
                    .map(|k| k.len())
            });
        if let Some(n) = prefix {
            let value_len: usize = line[i + n..]
                .chars()
                .take_while(|c| token_char(*c))
                .map(char::len_utf8)
                .sum();
            if value_len > 0 {
                out.push_str(&line[i..i + n]);
                out.push_str("***");
                i += n + value_len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn secret_never_prints() {
        let s = Secret("xoxb-FAKE".into());
        assert_eq!(format!("{s:?} {s}"), "<redacted> <redacted>");
        assert_eq!(s.expose(), "xoxb-FAKE");
    }

    #[test]
    fn file_secrets_are_trimmed_and_must_be_private() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("key");
        std::fs::write(&f, "  value-FAKE\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        let r = SecretRef::File(f.to_string_lossy().into_owned());
        assert_eq!(resolve(&r).unwrap().expose(), "value-FAKE");
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        let e = resolve(&r).unwrap_err().to_string();
        assert!(e.contains("chmod 600"), "{e}");
        assert!(!e.contains("FAKE"));
        let missing = SecretRef::File(d.path().join("nope").to_string_lossy().into_owned());
        assert!(resolve(&missing).is_err());
        std::fs::write(&f, "\n").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(resolve(&r).unwrap_err().to_string().contains("empty"));
    }

    #[test]
    fn keychain_reads_one_item_by_service_and_account() {
        assert_eq!(
            keychain_argv("svc", "acct"),
            [
                "security",
                "find-generic-password",
                "-s",
                "svc",
                "-a",
                "acct",
                "-w"
            ]
        );
    }

    #[test]
    fn masks_token_shapes() {
        for (line, want) in [
            (
                "posting with xoxb-1-FAKE-abc ok",
                "posting with xoxb-*** ok",
            ),
            (
                "app xapp-1-A0-FAKE, user xoxp-FAKE",
                "app xapp-***, user xoxp-***",
            ),
            ("legacy xoxa-2-FAKE", "legacy xoxa-***"),
            ("key=sk-ant-FAKE123", "key=sk-***"),
            (
                "gh ghp_FAKE gho_FAKE github_pat_11_FAKE",
                "gh ghp_*** gho_*** github_pat_***",
            ),
            (
                "Authorization: Bearer abc.def-FAKE",
                "Authorization: Bearer ***",
            ),
            ("authorization: bearer FAKE", "authorization: bearer ***"),
            ("url?access_token=FAKE&x=1", "url?access_token=***&x=1"),
            ("PASSWORD=FAKE done", "PASSWORD=*** done"),
            (
                "task-runner asked a question",
                "task-runner asked a question",
            ),
            ("risk-free disk-full", "risk-free disk-full"),
            ("token= nothing", "token= nothing"),
            ("unicode é xoxb-FAKE ü", "unicode é xoxb-*** ü"),
        ] {
            assert_eq!(mask(line), want, "{line}");
        }
    }
}
