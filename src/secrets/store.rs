//! Where the fleet account's Bitwarden login is kept: the login Keychain (service
//! `pooltime-secrets`), behind [`CredStore`] so tests never touch it.
//!
//! The items are written and read by the same program, `/usr/bin/security`: macOS trusts the
//! program that made an item to read it without asking, and an unattended machine has nobody to
//! answer. (Writing them from pooltime itself would trust only this build of pooltime, so every
//! read through `security`, and every read after an upgrade, would ask.)

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};

use super::Secret;

/// The Keychain service of the items.
pub const SERVICE: &str = "pooltime-secrets";
/// The Keychain accounts of the API key's `client_id`, its `client_secret` and the master
/// password.
pub const ACCOUNTS: [&str; 3] = ["bw-client-id", "bw-client-secret", "bw-password"];

/// What `pooltime secrets` says off macOS.
pub const NEEDS_MACOS: &str = "pooltime secrets needs macOS (it keeps its login in the Keychain)";

/// The program that writes and reads the items.
pub const SECURITY: &str = "/usr/bin/security";

/// How long writing the items may take (a locked Keychain asks for its password).
const WRITE_TIMEOUT: Duration = Duration::from_secs(120);

/// The fleet account's Bitwarden login: its personal API key and its master password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Creds {
    pub client_id: Secret,
    pub client_secret: Secret,
    pub password: Secret,
}

impl Creds {
    fn values(&self) -> [&Secret; 3] {
        [&self.client_id, &self.client_secret, &self.password]
    }
}

/// Keeps [`Creds`].
pub trait CredStore {
    /// The stored login, `None` when it isn't (all) there.
    fn load(&self) -> Result<Option<Creds>>;
    fn save(&self, c: &Creds) -> Result<()>;
}

/// The login Keychain, through `security`.
pub struct KeychainStore {
    security: PathBuf,
}

impl Default for KeychainStore {
    fn default() -> Self {
        Self::with_program(PathBuf::from(SECURITY))
    }
}

impl KeychainStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// With `security` at `security` (a stub in tests).
    pub fn with_program(security: PathBuf) -> Self {
        KeychainStore { security }
    }

    fn read(&self) -> Result<Option<Creds>> {
        let mut got = Vec::with_capacity(ACCOUNTS.len());
        for account in ACCOUNTS {
            match crate::plugins::secrets::keychain_lookup(&self.security, SERVICE, account)? {
                Some(v) => got.push(v),
                None => return Ok(None),
            }
        }
        let [client_id, client_secret, password]: [Secret; 3] =
            got.try_into().expect("one value per account");
        Ok(Some(Creds {
            client_id,
            client_secret,
            password,
        }))
    }

    /// Adds the items, or replaces the values of the ones there, then reads them back.
    fn write(&self, c: &Creds) -> Result<()> {
        let script = Secret::new(add_commands(c)?);
        let mut cmd = std::process::Command::new(&self.security);
        // The values go on stdin, never in argv (a process listing shows argv).
        cmd.arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = crate::util::spawn_retrying(&mut cmd).context("run `security`")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(script.expose().as_bytes())
                .context("write to `security`")?;
        }
        let status =
            crate::util::wait_with_deadline(&mut child, WRITE_TIMEOUT, Duration::from_millis(50))
                .context("wait for `security`")?
                .context("the Keychain did not answer (locked, or asking for permission?)")?;
        if !status.success() {
            bail!("couldn't save the Bitwarden login in the Keychain");
        }
        // `security -i` carries on past a failed command: what is there is what counts.
        if self.read()?.as_ref() != Some(c) {
            bail!("the Keychain didn't keep the Bitwarden login (is it locked?)");
        }
        Ok(())
    }
}

/// `security -i` commands that add or update the three items. Each value is passed as hex
/// (`-X`), so no quoting is needed. A value must be printable ASCII: `security -w` hands back
/// anything else as hex, which can't be told apart from a value that is hex.
fn add_commands(c: &Creds) -> Result<String> {
    let mut out = String::new();
    for (account, v) in ACCOUNTS.into_iter().zip(c.values()) {
        let v = v.expose();
        if v.is_empty() {
            bail!("the {account} value is empty");
        }
        if !v.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
            bail!(
                "the {account} value has characters other than printable ASCII, which the \
                 Keychain tool can't hand back as text"
            );
        }
        out.push_str(&format!(
            "add-generic-password -U -s {SERVICE} -a {account} -X {}\n",
            hex::encode(v)
        ));
    }
    Ok(out)
}

impl CredStore for KeychainStore {
    fn load(&self) -> Result<Option<Creds>> {
        if !cfg!(target_os = "macos") {
            bail!(NEEDS_MACOS);
        }
        self.read()
    }

    fn save(&self, c: &Creds) -> Result<()> {
        if !cfg!(target_os = "macos") {
            bail!(NEEDS_MACOS);
        }
        self.write(c)
    }
}

/// A [`CredStore`] in memory, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemStore(pub(crate) std::cell::RefCell<Option<Creds>>);

#[cfg(test)]
impl CredStore for MemStore {
    fn load(&self) -> Result<Option<Creds>> {
        Ok(self.0.borrow().clone())
    }

    fn save(&self, c: &Creds) -> Result<()> {
        *self.0.borrow_mut() = Some(c.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A stub `security`: logs its argv to `log`; `-i` appends stdin to `stdin`;
    /// `find-generic-password … -a ACCOUNT -w` prints `item-ACCOUNT`, or exits 44 without one.
    const STUB: &str = r#"#!/bin/sh
d="$(dirname "$0")"
{ printf 'argv:'; for a in "$@"; do printf ' %s' "$a"; done; printf '\n'; } >> "$d/log"
if [ "$1" = -i ]; then cat >> "$d/stdin"; exit 0; fi
[ -f "$d/item-$5" ] || exit 44
cat "$d/item-$5"; echo
"#;

    struct Stub {
        tmp: tempfile::TempDir,
    }

    impl Stub {
        fn new() -> Stub {
            let tmp = tempfile::tempdir().unwrap();
            let p = tmp.path().join("security");
            std::fs::write(&p, STUB).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            Stub { tmp }
        }

        fn store(&self) -> KeychainStore {
            KeychainStore::with_program(self.tmp.path().join("security"))
        }

        /// What the Keychain holds after a write (the stub keeps nothing itself).
        fn hold(&self, c: &Creds) {
            for (a, v) in ACCOUNTS.into_iter().zip(c.values()) {
                std::fs::write(self.tmp.path().join(format!("item-{a}")), v.expose()).unwrap();
            }
        }

        fn file(&self, name: &str) -> String {
            std::fs::read_to_string(self.tmp.path().join(name)).unwrap_or_default()
        }
    }

    fn creds() -> Creds {
        Creds {
            client_id: Secret::new("user.FAKE-ID"),
            client_secret: Secret::new("FAKE-SECRET"),
            password: Secret::new(r#"FAKE pass "q" 'q' \ end"#),
        }
    }

    #[test]
    fn the_keychain_items_are_pooltimes_own() {
        assert_eq!(
            crate::plugins::secrets::keychain_argv(SERVICE, ACCOUNTS[2]),
            [
                "security",
                "find-generic-password",
                "-s",
                "pooltime-secrets",
                "-a",
                "bw-password",
                "-w"
            ]
        );
        assert_eq!(
            KeychainStore::new().security,
            PathBuf::from("/usr/bin/security")
        );
    }

    #[test]
    fn values_are_written_on_stdin_and_read_through_the_same_program() {
        let s = Stub::new();
        let c = creds();
        s.hold(&c);
        s.store().write(&c).unwrap();
        let log = s.file("log");
        assert!(!log.contains("FAKE"), "{log}");
        assert!(!log.contains(&hex::encode("FAKE-SECRET")), "{log}");
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines[0], "argv: -i");
        assert_eq!(
            &lines[1..],
            ACCOUNTS.map(|a| format!("argv: find-generic-password -s pooltime-secrets -a {a} -w"))
        );
        let stdin = s.file("stdin");
        assert!(!stdin.contains("FAKE"), "values go as hex: {stdin}");
        let want: String = ACCOUNTS
            .into_iter()
            .zip(c.values())
            .map(|(a, v)| {
                format!(
                    "add-generic-password -U -s pooltime-secrets -a {a} -X {}\n",
                    hex::encode(v.expose())
                )
            })
            .collect();
        assert_eq!(stdin, want);
        assert_eq!(s.store().read().unwrap(), Some(c));
    }

    #[test]
    fn a_write_the_keychain_did_not_keep_fails() {
        let s = Stub::new();
        let e = s.store().write(&creds()).unwrap_err().to_string();
        assert!(e.contains("didn't keep"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
    }

    #[test]
    fn a_missing_item_is_no_login() {
        let s = Stub::new();
        assert_eq!(s.store().read().unwrap(), None);
        let c = creds();
        s.hold(&c);
        std::fs::remove_file(s.tmp.path().join("item-bw-password")).unwrap();
        assert_eq!(s.store().read().unwrap(), None);
    }

    #[test]
    fn values_the_keychain_tool_cannot_return_are_refused() {
        let s = Stub::new();
        let mut c = creds();
        c.password = Secret::new("pässword-FAKE");
        let e = s.store().write(&c).unwrap_err().to_string();
        assert!(
            e.contains("bw-password") && e.contains("printable ASCII"),
            "{e}"
        );
        assert!(!e.contains("FAKE"), "{e}");
        c.password = Secret::new("line\nbreak");
        assert!(s.store().write(&c).is_err());
        assert_eq!(s.file("log"), "", "nothing ran");
    }

    #[test]
    fn creds_never_print() {
        let c = creds();
        assert!(!format!("{c:?}").contains("FAKE"));
    }
}
