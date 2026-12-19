//! Claude Code's own MCP OAuth sign-ins (`claude mcp login`, `/mcp`), as Claude Code keeps them
//! with its login: the `mcpOAuth` map of its credential store.
//!
//! - **Where.** On macOS a Keychain generic password whose service is `Claude Code-credentials`
//!   for the default config dir, or `Claude Code-credentials-<h>` for a `CLAUDE_CONFIG_DIR`,
//!   `<h>` being the first 8 hex digits of the SHA-256 of that path; elsewhere, and on macOS when
//!   the Keychain can't be written (over SSH), `<config dir>/.credentials.json` (0600). Both hold
//!   the same JSON object.
//! - **What.** `{"claudeAiOauth": {…}, "mcpOAuth": {"<server name>|<16 hex>": {…}}}`. The hex is
//!   the start of the SHA-256 of the server's `{"type","url","headers"}` config. An entry has
//!   `serverName` (`plugin:<plugin>:<server>` for a plugin's), `serverUrl`, `clientId`,
//!   `accessToken`, `refreshToken`, `expiresAt` (ms), `scope`, `issuer`, `redirectUri` and a
//!   `discoveryState` (`authorizationServerUrl`, `resourceMetadataUrl`…); a client secret, when
//!   there is one, as `clientSecret` (read from `mcpOAuthClientConfig` under the same key too).
//!
//! Everything here is a credential: nothing read is ever logged or printed, and [`McpCred`]'s
//! `Debug` leaves the tokens out. Writes only ever take entries out, re-reading the store right
//! before (Claude Code writes it too), and keep every other byte's meaning.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

const SERVICE: &str = "Claude Code-credentials";
const FILE: &str = ".credentials.json";
const KEY: &str = "mcpOAuth";
const CLIENT_CONFIG_KEY: &str = "mcpOAuthClientConfig";

/// One MCP server's sign-in.
#[derive(Clone, PartialEq, Eq)]
pub struct McpCred {
    /// Its key in `mcpOAuth` (`<server name>|<hash>`).
    pub key: String,
    pub server_name: String,
    pub server_url: String,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub refresh_token: Option<String>,
    /// When the access token expires (ms since the epoch); 0: unknown.
    pub expires_ms: u64,
    pub scope: Option<String>,
    /// The authorization server it signed in with.
    pub issuer: Option<String>,
}

impl std::fmt::Debug for McpCred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpCred")
            .field("server_name", &self.server_name)
            .field("server_url", &self.server_url)
            .field("has_refresh_token", &self.refresh_token.is_some())
            .field("expires_ms", &self.expires_ms)
            .finish_non_exhaustive()
    }
}

/// Where a store lives: a Keychain item or a file.
pub trait Store: Send + Sync {
    /// For messages (never a value).
    fn describe(&self) -> String;
    /// The store's text; `None` when there is none.
    fn read(&self) -> Result<Option<String>>;
    fn write(&self, body: &str) -> Result<()>;
}

/// `<config dir>/.credentials.json`.
pub struct FileStore(pub PathBuf);

impl Store for FileStore {
    fn describe(&self) -> String {
        self.0.display().to_string()
    }

    fn read(&self) -> Result<Option<String>> {
        match std::fs::read_to_string(&self.0) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", self.0.display())),
        }
    }

    fn write(&self, body: &str) -> Result<()> {
        crate::fsutil::atomic_write(&self.0, body.as_bytes(), 0o600)
            .with_context(|| format!("write {}", self.0.display()))
    }
}

/// A macOS Keychain generic password, through `/usr/bin/security` (as Claude Code reaches it).
/// The value is written as hex on `security -i`'s stdin, never as an argument.
pub struct Keychain {
    pub service: String,
}

const SECURITY: &str = "/usr/bin/security";

impl Keychain {
    /// The item's account (needed to update it in place), from its attributes.
    fn account(&self) -> Result<String> {
        let out = std::process::Command::new(SECURITY)
            .args(["find-generic-password", "-s", &self.service])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .context("run security")?;
        anyhow::ensure!(out.status.success(), "the Keychain item is gone");
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .find_map(|l| {
                l.trim()
                    .strip_prefix("\"acct\"<blob>=\"")
                    .and_then(|r| r.strip_suffix('"'))
                    .map(str::to_owned)
            })
            .context("the Keychain item's account couldn't be read")
    }
}

impl Store for Keychain {
    fn describe(&self) -> String {
        format!("the Keychain item {:?}", self.service)
    }

    fn read(&self) -> Result<Option<String>> {
        let out = std::process::Command::new(SECURITY)
            .args(["find-generic-password", "-s", &self.service, "-w"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .context("run security")?;
        if !out.status.success() {
            // 44: no such item. Anything else: locked, or access refused.
            if out.status.code() == Some(44) {
                return Ok(None);
            }
            bail!(
                "{} couldn't be read (the Keychain is locked, or access was refused)",
                self.describe()
            );
        }
        let text = String::from_utf8(out.stdout)
            .context("not text")?
            .trim_end_matches('\n')
            .to_owned();
        // `security -w` prints a value that isn't plain text as hex.
        if !text.trim_start().starts_with('{') {
            if let Some(s) = hex::decode(text.trim())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
            {
                return Ok(Some(s));
            }
        }
        Ok(Some(text))
    }

    fn write(&self, body: &str) -> Result<()> {
        use std::io::Write;
        let account = self.account()?;
        anyhow::ensure!(
            !account.contains(['"', '\\', '\n']) && !self.service.contains(['"', '\\', '\n']),
            "the Keychain item's names can't be passed to security safely"
        );
        let mut child = std::process::Command::new(SECURITY)
            .arg("-i")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("run security")?;
        {
            let mut stdin = child.stdin.take().context("security's stdin")?;
            writeln!(
                stdin,
                "add-generic-password -U -a \"{account}\" -s \"{}\" -X {}",
                self.service,
                hex::encode(body.as_bytes())
            )?;
        }
        let status = child.wait()?;
        anyhow::ensure!(status.success(), "{} couldn't be written", self.describe());
        Ok(())
    }
}

/// The Keychain service names Claude Code may use for the config dir `dir`: with a suffix for a
/// `CLAUDE_CONFIG_DIR` (as given, then as resolved), and none for the default `~/.claude`.
pub fn keychain_services(dir: &Path, home: &Path) -> Vec<String> {
    let suffix = |p: &Path| {
        let h = crate::fleet::sync::sha256_hex(p.to_string_lossy().as_bytes());
        format!("{SERVICE}-{}", &h[..8])
    };
    let mut out = Vec::new();
    if dir == home.join(".claude") {
        out.push(SERVICE.to_owned());
    }
    out.push(suffix(dir));
    if let Ok(real) = std::fs::canonicalize(dir) {
        let s = suffix(&real);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// The stores Claude Code may keep `dir`'s sign-ins in, the one it reads first first.
pub fn stores(dir: &Path, home: &Path) -> Vec<Box<dyn Store>> {
    let mut out: Vec<Box<dyn Store>> = Vec::new();
    if cfg!(target_os = "macos") {
        for service in keychain_services(dir, home) {
            out.push(Box::new(Keychain { service }));
        }
    }
    out.push(Box::new(FileStore(dir.join(FILE))));
    out
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The sign-ins in a store's text.
pub fn parse(body: &str) -> Result<Vec<McpCred>> {
    let v: Value = serde_json::from_str(body).context("the credential store isn't JSON")?;
    let client_cfg = v.get(CLIENT_CONFIG_KEY);
    let mut out = Vec::new();
    for (key, e) in v.get(KEY).and_then(Value::as_object).into_iter().flatten() {
        let server_name = text(e, "serverName")
            .or_else(|| key.split_once('|').map(|(n, _)| n.to_owned()))
            .unwrap_or_default();
        let issuer = text(e, "issuer").or_else(|| {
            e.get("discoveryState")
                .and_then(|d| text(d, "authorizationServerUrl"))
        });
        out.push(McpCred {
            key: key.clone(),
            server_name,
            server_url: text(e, "serverUrl").unwrap_or_default(),
            client_id: text(e, "clientId"),
            client_secret: text(e, "clientSecret").or_else(|| {
                client_cfg
                    .and_then(|c| c.get(key))
                    .and_then(|c| text(c, "clientSecret"))
            }),
            refresh_token: text(e, "refreshToken"),
            expires_ms: e.get("expiresAt").and_then(Value::as_u64).unwrap_or(0),
            scope: text(e, "scope"),
            issuer,
        });
    }
    Ok(out)
}

/// Every sign-in in `stores`, each key once (the first store's wins, as Claude Code reads it),
/// and what couldn't be read.
pub fn read_all(stores: &[Box<dyn Store>]) -> (Vec<McpCred>, Vec<String>) {
    let (mut out, mut errors) = (Vec::<McpCred>::new(), Vec::new());
    for s in stores {
        match s.read() {
            Ok(Some(body)) => match parse(&body) {
                Ok(creds) => {
                    for c in creds {
                        if !out.iter().any(|o| o.key == c.key) {
                            out.push(c);
                        }
                    }
                }
                Err(e) => errors.push(format!("{}: {e:#}", s.describe())),
            },
            Ok(None) => {}
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    (out, errors)
}

/// `body` without the `mcpOAuth` (and `mcpOAuthClientConfig`) entries `keys`; `None` when it has
/// none of them. Everything else is kept as it was (order included); the text stays compact or
/// pretty as it was.
pub fn without(body: &str, keys: &[String]) -> Result<Option<String>> {
    let mut v: Value = serde_json::from_str(body).context("the credential store isn't JSON")?;
    let Some(obj) = v.as_object_mut() else {
        bail!("the credential store isn't a JSON object");
    };
    let mut changed = false;
    for k in [KEY, CLIENT_CONFIG_KEY] {
        if let Some(m) = obj.get_mut(k).and_then(Value::as_object_mut) {
            for key in keys {
                changed |= m.shift_remove(key).is_some();
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    let pretty = body.trim_start().starts_with("{\n");
    let out = if pretty {
        serde_json::to_string_pretty(&v)?
    } else {
        serde_json::to_string(&v)?
    };
    Ok(Some(out))
}

/// Take the sign-ins `keys` out of every store holding one, re-reading each right before. The
/// stores written.
pub fn remove(stores: &[Box<dyn Store>], keys: &[String]) -> Result<Vec<String>> {
    let mut wrote = Vec::new();
    for s in stores {
        let Some(body) = s.read()? else {
            continue;
        };
        if let Some(next) = without(&body, keys)? {
            s.write(&next)?;
            wrote.push(s.describe());
        }
    }
    Ok(wrote)
}

/// Whether a sign-in's key (`<server name>|<hash>`) is for `name`.
pub fn key_is_for(key: &str, name: &str) -> bool {
    key.split_once('|').is_some_and(|(n, _)| n == name)
}

/// The names in `.claude.json`'s `claudeAiMcpEverConnected`: connectors of the claude.ai
/// account (`claude.ai Gmail`), signed in on claude.ai, not kept here.
pub fn claude_ai_connectors(claude_json: &Value) -> Vec<String> {
    claude_json
        .get("claudeAiMcpEverConnected")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> String {
        json!({
            "claudeAiOauth": {"accessToken": "", "expiresAt": 1},
            "mcpOAuth": {
                "plugin:chat:chat|0123456789abcdef": {
                    "serverName": "plugin:chat:chat",
                    "serverUrl": "https://mcp.example.com/mcp",
                    "clientId": "client-1",
                    "accessToken": "AT-SECRET",
                    "refreshToken": "RT-SECRET",
                    "expiresAt": 1_900_000_000_000u64,
                    "scope": "read",
                    "discoveryState": {"authorizationServerUrl": "https://auth.example.com"},
                },
                "tracker|fedcba9876543210": {
                    "serverName": "tracker",
                    "serverUrl": "https://tracker.example.com/mcp",
                    "clientId": "client-2",
                    "accessToken": "AT2",
                    "issuer": "https://tracker.example.com",
                },
            },
            "mcpOAuthClientConfig": {
                "tracker|fedcba9876543210": {"clientSecret": "CS-SECRET"}
            }
        })
        .to_string()
    }

    #[test]
    fn sign_ins_are_read_with_their_client_and_issuer_and_never_debug_printed() {
        let c = parse(&sample()).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].server_name, "plugin:chat:chat");
        assert_eq!(c[0].refresh_token.as_deref(), Some("RT-SECRET"));
        assert_eq!(c[0].issuer.as_deref(), Some("https://auth.example.com"));
        assert_eq!(c[0].expires_ms, 1_900_000_000_000);
        assert_eq!(c[1].refresh_token, None);
        assert_eq!(c[1].client_secret.as_deref(), Some("CS-SECRET"));
        assert_eq!(c[1].issuer.as_deref(), Some("https://tracker.example.com"));
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("SECRET") && !dbg.contains("client-"), "{dbg}");
        assert!(key_is_for(&c[1].key, "tracker") && !key_is_for(&c[1].key, "track"));
    }

    #[test]
    fn removing_takes_out_only_those_entries_and_keeps_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(FILE);
        std::fs::write(&f, sample()).unwrap();
        let stores: Vec<Box<dyn Store>> = vec![Box::new(FileStore(f.clone()))];
        let wrote = remove(&stores, &["tracker|fedcba9876543210".into()]).unwrap();
        assert_eq!(wrote.len(), 1);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        assert!(v["mcpOAuth"]["tracker|fedcba9876543210"].is_null());
        assert!(v["mcpOAuthClientConfig"]["tracker|fedcba9876543210"].is_null());
        assert_eq!(
            v["mcpOAuth"]["plugin:chat:chat|0123456789abcdef"]["refreshToken"],
            "RT-SECRET"
        );
        assert_eq!(v["claudeAiOauth"]["expiresAt"], 1);
        // Top-level key order kept.
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["claudeAiOauth", "mcpOAuth", "mcpOAuthClientConfig"]);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Nothing left to take: not written again.
        assert!(remove(&stores, &["tracker|fedcba9876543210".into()])
            .unwrap()
            .is_empty());
        let (all, errors) = read_all(&stores);
        assert_eq!(all.len(), 1);
        assert!(errors.is_empty());
    }

    #[test]
    fn the_keychain_service_follows_the_config_dir() {
        let home = Path::new("/home/user");
        assert_eq!(
            keychain_services(&home.join(".claude"), home)[0],
            "Claude Code-credentials"
        );
        let s = keychain_services(&home.join(".claude-personal"), home);
        let h = crate::fleet::sync::sha256_hex(b"/home/user/.claude-personal");
        assert_eq!(s, vec![format!("Claude Code-credentials-{}", &h[..8])]);
    }

    #[test]
    fn connectors_of_the_claude_ai_account_are_named() {
        let cj = json!({"claudeAiMcpEverConnected": ["claude.ai Mail", "claude.ai Drive"]});
        assert_eq!(
            claude_ai_connectors(&cj),
            ["claude.ai Mail", "claude.ai Drive"]
        );
    }
}
