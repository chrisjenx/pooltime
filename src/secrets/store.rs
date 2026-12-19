//! Where the fleet account's Bitwarden login is kept: the login Keychain (service
//! `pooltime-secrets`), behind [`CredStore`] so tests never touch it.

use anyhow::Result;

use super::Secret;

/// The Keychain service of the items.
pub const SERVICE: &str = "pooltime-secrets";
/// The Keychain accounts of the API key's `client_id`, its `client_secret` and the master
/// password.
pub const ACCOUNTS: [&str; 3] = ["bw-client-id", "bw-client-secret", "bw-password"];

/// What `pooltime secrets` says off macOS.
pub const NEEDS_MACOS: &str = "pooltime secrets needs macOS (it keeps its login in the Keychain)";

/// The fleet account's Bitwarden login: its personal API key and its master password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Creds {
    pub client_id: Secret,
    pub client_secret: Secret,
    pub password: Secret,
}

/// Keeps [`Creds`].
pub trait CredStore {
    /// The stored login, `None` when it isn't (all) there.
    fn load(&self) -> Result<Option<Creds>>;
    fn save(&self, c: &Creds) -> Result<()>;
}

/// The login Keychain.
pub struct KeychainStore;

impl CredStore for KeychainStore {
    fn load(&self) -> Result<Option<Creds>> {
        if !cfg!(target_os = "macos") {
            anyhow::bail!(NEEDS_MACOS);
        }
        let mut got = Vec::with_capacity(ACCOUNTS.len());
        for account in ACCOUNTS {
            match crate::plugins::secrets::keychain_lookup(SERVICE, account)? {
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

    #[cfg(target_os = "macos")]
    fn save(&self, c: &Creds) -> Result<()> {
        // Adds the item, or replaces the value of the one that is there.
        for (account, v) in ACCOUNTS
            .into_iter()
            .zip([&c.client_id, &c.client_secret, &c.password])
        {
            security_framework::passwords::set_generic_password(
                SERVICE,
                account,
                v.expose().as_bytes(),
            )
            .map_err(|e| {
                anyhow::anyhow!(
                    "couldn't save the Bitwarden login in the Keychain (Security framework error {})",
                    e.code()
                )
            })?;
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    fn save(&self, _c: &Creds) -> Result<()> {
        anyhow::bail!(NEEDS_MACOS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn creds_never_print() {
        let c = Creds {
            client_id: Secret::new("user.FAKE-ID"),
            client_secret: Secret::new("FAKE-SECRET"),
            password: Secret::new("FAKE-PASSWORD"),
        };
        assert!(!format!("{c:?}").contains("FAKE"));
    }
}
