//! Secrets by reference (D9): resolved on demand, never logged, and masked out of plugin logs.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use anyhow::{bail, Context};

use super::config::SecretRef;

pub use crate::secrets::Secret;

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
    Ok(Secret::new(v))
}

/// How long reading a Keychain item may take.
const KEYCHAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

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
    keychain_lookup(std::path::Path::new("security"), service, account)?
        .with_context(|| format!("no Keychain item for service {service:?}, account {account:?}"))
}

/// `security`'s exit code for an item that isn't there (`errSecItemNotFound`).
const SECURITY_NOT_FOUND: i32 = 44;

/// The Keychain item `service`/`account`, `None` when there is none (macOS only: runs `security`,
/// the program at `program`, giving up after a while).
pub(crate) fn keychain_lookup(
    program: &std::path::Path,
    service: &str,
    account: &str,
) -> anyhow::Result<Option<Secret>> {
    let argv = keychain_argv(service, account);
    let mut cmd = std::process::Command::new(program);
    cmd.args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = crate::util::spawn_retrying(&mut cmd).context("run `security`")?;
    // A locked Keychain can wait on a dialog nobody answers (a daemon has no screen).
    let status = crate::util::wait_with_deadline(
        &mut child,
        KEYCHAIN_TIMEOUT,
        std::time::Duration::from_millis(50),
    )
    .context("wait for `security`")?
    .with_context(|| {
        format!(
            "the Keychain did not answer within {}s (locked, or asking for permission?)",
            KEYCHAIN_TIMEOUT.as_secs()
        )
    })?;
    let mut stdout = Vec::new();
    if let Some(mut o) = child.stdout.take() {
        use std::io::Read;
        let _ = o.read_to_end(&mut stdout);
    }
    if status.code() == Some(SECURITY_NOT_FOUND) {
        return Ok(None);
    }
    if !status.success() {
        bail!("couldn't read the Keychain item for service {service:?}, account {account:?}");
    }
    let v = String::from_utf8(stdout).context("the Keychain item is not text")?;
    let v = v.trim_end_matches(['\n', '\r']);
    if v.is_empty() {
        bail!("the Keychain item for service {service:?}, account {account:?} is empty");
    }
    Ok(Some(Secret::new(v)))
}

/// `line` with credentials replaced by `***` (the key or prefix stays visible): see
/// [`crate::redact`].
pub fn mask(line: &str) -> String {
    crate::redact::redact(line, "***")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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
            ("token= nothing", "token= ***"),
            ("unicode é xoxb-FAKE ü", "unicode é xoxb-*** ü"),
        ] {
            assert_eq!(mask(line), want, "{line}");
        }
    }
}
