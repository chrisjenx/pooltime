//! What the files of a moved session's checkout that git does not track hold: whether one is a
//! secret, or may hold one ([`checkout_secret`]). Such a file is never copied to the target; an
//! env file's keys are restored there from Bitwarden's Deploy collection ([`EnvNeed`],
//! [`super::restore`]). A move looks at nothing outside the checkout.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fleet::agent::files::sensitive;

/// An env file of the checkout, and its keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvNeed {
    /// Relative to the checkout's top.
    pub path: PathBuf,
    #[serde(default)]
    pub keys: Vec<String>,
}

/// Whether a file's name looks like key material, by whole word parts (split at anything but
/// letters and digits) or extension: `*.key`, `*_key`, `*-key`, `api_key`, `apikey`, `*.pem` and
/// other key stores, `id_*`, or a part `token`, `secret`, `credential`, `creds`, `password`,
/// `passwd`, `pass`, `pwd`, `signing`, `auth`, `oauth`, `session`, `cookie` or `jwt` (plurals
/// too). `hotkeys.json`, `keyboard.json`, `monkey.png` and `author.txt` are not.
fn key_like(rel: &Path) -> bool {
    let n = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    const EXT: &[&str] = &[
        ".key",
        ".pem",
        ".p12",
        ".pfx",
        ".seal",
        ".jks",
        ".keystore",
        ".gpg",
        ".asc",
        ".age",
        ".kdbx",
    ];
    const PARTS: &[&str] = &[
        "key",
        "apikey",
        "token",
        "tokens",
        "secret",
        "secrets",
        "credential",
        "credentials",
        "creds",
        "password",
        "passwords",
        "passwd",
        "pass",
        "pwd",
        "signing",
        "auth",
        "oauth",
        "session",
        "cookie",
        "cookies",
        "jwt",
    ];
    EXT.iter().any(|e| n.ends_with(e))
        || n.starts_with("id_")
        || n.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|p| PARTS.contains(&p))
}

/// Text that marks key material, looked for in every file's first bytes.
const KEY_MATERIAL: &[&str] = &[
    "-----BEGIN ",
    "AGE-SECRET-KEY-",
    "PuTTY-User-Key-File",
    "\"private_key\"",
    "\"refresh_token\"",
    "\"access_token\"",
];

/// Text that marks a credential inside a file, looked for in all of it
/// ([`has_credential`]).
const CREDENTIALS: &[&[u8]] = &[
    b"-----BEGIN",
    b"PRIVATE KEY",
    b"AGE-SECRET-KEY-",
    b"Bearer ",
    b"ghp_",
    b"github_pat_",
    b"glpat-",
    b"xoxb-",
    b"xoxp-",
    b"xoxa-",
    b"xoxe-",
    b"xapp-",
    b"sk_live_",
    b"AKIA",
    // A JWT's usual headers (`{"alg"`, `{"typ"`).
    b"eyJhbGci",
    b"eyJ0eXAi",
    b"\"access_token\"",
    b"\"refresh_token\"",
    b"\"client_secret\"",
    b"\"id_token\"",
    b"\"password\"",
    b"\"api_key\"",
    b"\"apiKey\"",
    b"\"accessToken\"",
    b"\"refreshToken\"",
    b"\"clientSecret\"",
    b"\"idToken\"",
];

/// Prefixes that mark a token only at the start of a word and followed by at least this many
/// token characters (`disk-usage`, `task-list` or `shelf_` are not tokens).
const TOKENS: &[(&[u8], usize)] = &[
    (b"sk-", 20),
    (b"gho_", 20),
    (b"ghu_", 20),
    (b"ghs_", 20),
    (b"ghr_", 20),
    (b"ya29.", 20),
    (b"AIza", 30),
    (b"npm_", 30),
    (b"hf_", 30),
];

/// Whether `b` holds one of [`CREDENTIALS`], a token ([`TOKENS`]), an AWS key id (`ASIA` and 16
/// capitals or digits) or a JWT (`eyJ…` then base64url, a dot, base64url, a dot).
fn has_credential(b: &[u8]) -> bool {
    let key_char = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
    let run = |from: usize| {
        b.get(from..)
            .map_or(0, |r| r.iter().take_while(|c| key_char(**c)).count())
    };
    let word_start = |i: usize| i == 0 || !key_char(b[i - 1]);
    let jwt = |i: usize| {
        // Its header and payload: base64url, each ended by a dot.
        let first = run(i);
        let dot1 = i + first;
        if first < 10 || b.get(dot1) != Some(&b'.') {
            return false;
        }
        let second = run(dot1 + 1);
        second >= 10 && b.get(dot1 + 1 + second) == Some(&b'.')
    };
    let aws = |i: usize| {
        b[i + 4..]
            .iter()
            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            .count()
            >= 16
    };
    // The bytes a marker can start with: every other position is passed over at once.
    const FIRST: [bool; 256] = {
        let mut t = [false; 256];
        let mut k = 0;
        while k < CREDENTIALS.len() {
            t[CREDENTIALS[k][0] as usize] = true;
            k += 1;
        }
        let mut k = 0;
        while k < TOKENS.len() {
            t[TOKENS[k].0[0] as usize] = true;
            k += 1;
        }
        t[b'A' as usize] = true;
        t[b'e' as usize] = true;
        t
    };
    (0..b.len()).any(|i| {
        if !FIRST[b[i] as usize] {
            return false;
        }
        let at = &b[i..];
        CREDENTIALS.iter().any(|c| at.starts_with(c))
            || (word_start(i)
                && (TOKENS
                    .iter()
                    .any(|(p, min)| at.starts_with(p) && run(i + p.len()) >= *min)
                    || (at.starts_with(b"ASIA") && aws(i))
                    || (at.starts_with(b"eyJ") && jwt(i))))
    })
}

/// How many of a file's first bytes are looked at.
const HEAD: usize = 4096;
/// A raw key is at most this big ([`raw_key`]).
const DATA_SIZE: u64 = 64 << 10;

/// What a file is.
#[derive(Debug, PartialEq, Eq)]
enum Kind {
    /// A plain file.
    Data,
    /// A secret.
    Secret,
    /// Maybe a secret.
    Private,
}

/// The first [`HEAD`] bytes of `p`.
fn head(p: &Path) -> Vec<u8> {
    let mut b = vec![0u8; HEAD];
    let n = std::fs::File::open(p)
        .and_then(|mut f| f.read(&mut b))
        .unwrap_or(0);
    b.truncate(n);
    b
}

/// Whether `p` holds a credential anywhere ([`has_credential`], read in pieces that overlap).
/// A file that can't be opened or read all through counts as holding one: it is never copied
/// unchecked. Not found: text in UTF-16, inside a compressed store (gzip, LevelDB, an archive)
/// or split across an SQLite database's overflow pages.
fn holds_credentials(p: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(p) else {
        return true;
    };
    let keep = 512;
    let mut buf = vec![0u8; 1 << 20];
    let mut tail: Vec<u8> = Vec::new();
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => return false,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return true,
            Ok(n) => n,
        };
        tail.extend_from_slice(&buf[..n]);
        if has_credential(&tail) {
            return true;
        }
        let cut = tail.len().saturating_sub(keep);
        tail.drain(..cut);
    }
}

/// Whether a file's first bytes `h` (of a file `len` long) look like a raw key: up to 64 KiB of
/// bytes that are not text, or one word of 16 to 1024 key characters (hex, base64).
fn raw_key(h: &[u8], len: u64) -> bool {
    if len == 0 || len > DATA_SIZE || known_format(h) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(h) else {
        return true;
    };
    if text.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return true;
    }
    let t = text.trim();
    (16..=1024).contains(&t.len())
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c))
}

/// Whether `h` starts like a file format that is not a key: an SQLite database, an image, a PDF
/// or a compressed file.
fn known_format(h: &[u8]) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"SQLite format 3\0",
        // An SQLite write-ahead log, and a rollback journal.
        b"\x37\x7f\x06\x82",
        b"\x37\x7f\x06\x83",
        b"\xd9\xd5\x05\xf9\x20\xa1\x63\xd7",
        b"\x89PNG\r\n\x1a\n",
        b"\xff\xd8\xff",
        b"GIF87a",
        b"GIF89a",
        b"%PDF-",
        b"\x1f\x8b",
        b"PK\x03\x04",
        b"\x28\xb5\x2f\xfd",
    ];
    MAGIC.iter().any(|m| h.starts_with(m))
}

/// What the file `abs` (`rel` in the checkout) is:
/// - a **secret** when [`sensitive`] matches it, or it is private (no group or other access)
///   and holds key material ([`KEY_MATERIAL`]), or is named like it ([`key_like`]) and looks
///   like a key ([`raw_key`]);
/// - **maybe one** when it is named like a key or holds key material but is not one of those
///   (readable by others, or not key-shaped), when it is private and looks like a raw key
///   whatever its name, or when it holds a credential anywhere, whatever its mode
///   ([`has_credential`]);
/// - else **data**, whatever its mode.
fn kind(abs: &Path, rel: &Path, meta: &std::fs::Metadata) -> Kind {
    if sensitive(rel) {
        return Kind::Secret;
    }
    let private = meta.permissions().mode() & 0o077 == 0;
    let h = head(abs);
    let material = KEY_MATERIAL
        .iter()
        .any(|k| String::from_utf8_lossy(&h).contains(k));
    let named = key_like(rel);
    let raw = raw_key(&h, meta.len());
    if private && (material || (named && raw)) {
        return Kind::Secret;
    }
    // Named like a key, or holding key material, but not a key file anyone keeps private. Also a
    // private file shaped like a raw key, whatever its name, or any file holding a credential:
    // no list of markers knows every format.
    if named || material || (private && raw) || holds_credentials(abs) {
        Kind::Private
    } else {
        Kind::Data
    }
}

/// What a file of a moved session's checkout that git does not track is, for the whole-tree
/// gather ([`super::tree`]): [`kind`] in full (the name alone, key material, a raw key, and a
/// credential anywhere in it), and besides, in a config-shaped file ([`config_shaped`]), a line
/// that sets a password, secret, token or key (`storePassword=…`). `Some(true)`: a secret,
/// `Some(false)`: maybe one; neither is ever copied. `None`: a plain file.
///
/// One exception, for a file git sees (untracked, not `ignored`): source code named like a key
/// (`auth.ts`, `token_count.rs`) is code a session writes; it goes (in the WIP commit) unless it
/// holds key material or a credential. A git-ignored one (`src/secrets.ts`) gets [`kind`] in
/// full.
pub(super) fn checkout_secret(
    abs: &Path,
    rel: &Path,
    meta: &std::fs::Metadata,
    ignored: bool,
) -> Option<bool> {
    match kind(abs, rel, meta) {
        Kind::Secret => Some(true),
        Kind::Private if !ignored && source_code(rel) && !holds_key(abs, meta) => None,
        Kind::Private => Some(false),
        Kind::Data if config_shaped(rel) && sets_credential(abs) => Some(false),
        Kind::Data => None,
    }
}

/// Whether `rel` is a source file by its extension.
fn source_code(rel: &Path) -> bool {
    const EXT: &[&str] = &[
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "kt", "kts", "java", "swift",
        "m", "mm", "c", "cc", "cpp", "h", "hpp", "cs", "rb", "php", "ex", "exs", "erl", "dart",
        "scala", "clj", "hs", "zig", "lua", "vue", "svelte",
    ];
    rel.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXT.contains(&e))
}

/// Whether the file `abs` holds key material in its first bytes, looks like a raw key while
/// private, or holds a credential anywhere: what makes a file a secret besides its name.
fn holds_key(abs: &Path, meta: &std::fs::Metadata) -> bool {
    let h = head(abs);
    let material = KEY_MATERIAL
        .iter()
        .any(|k| String::from_utf8_lossy(&h).contains(k));
    let private = meta.permissions().mode() & 0o077 == 0;
    material || (private && raw_key(&h, meta.len())) || holds_credentials(abs)
}

/// Whether `rel` is named like a config or script file whose `NAME=value` lines may set a
/// credential: `*.properties`, `*.ini`, `*.cfg`, `*.conf`, `*.toml`, `*.yml`, `*.yaml`, a shell
/// script, or a file without an extension (`.secrets`).
fn config_shaped(rel: &Path) -> bool {
    let n = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let ext = n.trim_start_matches('.').rsplit_once('.').map(|(_, e)| e);
    match ext {
        None => true,
        Some(e) => matches!(
            e,
            "properties"
                | "ini"
                | "cfg"
                | "conf"
                | "toml"
                | "yml"
                | "yaml"
                | "sh"
                | "bash"
                | "zsh"
                | "env"
                | "local"
        ),
    }
}

/// The most of a config file [`sets_credential`] reads.
const CONFIG_READ: u64 = 1 << 20;

/// The parts of a key name, lowercase: split at `_`, `-`, `.` and where a lowercase letter or
/// digit meets a capital (`storePassword` is `store`, `password`).
fn name_parts(name: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if matches!(c, '_' | '-' | '.') {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
            parts.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// What a key name says its value is ([`credential_name`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CredentialName {
    /// A password or secret: any real value counts, however short.
    Password,
    /// A token or key: one that looks like one (long enough).
    Token,
}

/// Whether a key name names a credential, and which kind: a part `password`, `passwd`, `pwd`,
/// `pass`, `secret` or `pin` (`storePassword`, `client_secret`) is a password; a part `token`,
/// `apikey`, `credential(s)`, or the parts `api key`, `private key` or `access key` together, a
/// token. `max_tokens` and `keyboard_layout` are neither.
fn credential_name(name: &str) -> Option<CredentialName> {
    const PASSWORD: &[&str] = &["password", "passwd", "pwd", "pass", "secret", "pin"];
    const TOKEN: &[&str] = &["token", "apikey", "credential", "credentials"];
    const TWO: &[[&str; 2]] = &[["api", "key"], ["private", "key"], ["access", "key"]];
    let p = name_parts(name);
    if p.iter().any(|x| PASSWORD.contains(&x.as_str())) {
        return Some(CredentialName::Password);
    }
    let token = p.iter().any(|x| TOKEN.contains(&x.as_str()))
        || p.windows(2)
            .any(|w| TWO.iter().any(|t| w[0] == t[0] && w[1] == t[1]));
    token.then_some(CredentialName::Token)
}

/// Whether `v` is a template reference standing for the whole value: `$NAME`, `${NAME}`,
/// `${NAME:-}`, `${NAME:?message}`, `%(name)s`, `{{ name }}` or `<…>`; `${NAME:-hunter2}` is
/// not (its default is a value). `$uper$ecret1` or a `$2b$12$…` hash is
/// not.
fn template_value(v: &str) -> bool {
    fn ident(s: &str) -> bool {
        let mut c = s.chars();
        c.next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
            && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }
    if let Some(inner) = v.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
        let end = inner
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(inner.len());
        let (name, rest) = inner.split_at(end);
        // `${NAME:-word}` and the like: a placeholder only with no word, or when the word is an
        // error message (`:?`, `?`); any other default is a value, so it counts as real.
        let default_ok = rest.is_empty()
            || [":-", "-", ":=", "=", ":?", "?", ":+", "+"]
                .iter()
                .find(|op| rest.starts_with(**op))
                .is_some_and(|op| {
                    let word = &rest[op.len()..];
                    !word.contains(['{', '}', '$']) && (word.is_empty() || op.ends_with('?'))
                });
        return ident(name) && default_ok;
    }
    if let Some(name) = v.strip_prefix('$') {
        return ident(name);
    }
    if let Some(name) = v.strip_prefix("%(").and_then(|r| r.strip_suffix(")s")) {
        return ident(name);
    }
    if let Some(inner) = v.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
        return !inner.trim().is_empty() && !inner.contains("{{") && !inner.contains("}}");
    }
    if let Some(inner) = v.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        return !inner.is_empty() && !inner.contains(['<', '>']);
    }
    false
}

/// Whether a value set in a config file under a credential name of kind `kind` looks like a
/// real one. Not one: an empty value, a boolean, a whole template reference
/// ([`template_value`]), only `x`s or only `*`s, or exactly (any case) one of the stand-in
/// words (`changeme`, `example`, `your_password`, `redacted`, …); any extra character makes
/// it real. A password (any length) counts when it is a number too; a token needs 12
/// characters and not to be a number.
fn credential_value(v: &str, kind: CredentialName) -> bool {
    const STAND_INS: &[&str] = &[
        "changeme",
        "change_me",
        "example",
        "password",
        "secret",
        "your_password",
        "your-password",
        "<redacted>",
        "redacted",
        "todo",
        "none",
        "null",
        "placeholder",
    ];
    let v = v
        .trim()
        .trim_end_matches(',')
        .trim_matches(|c| c == '"' || c == '\'');
    let low = v.to_ascii_lowercase();
    let placeholder = template_value(v)
        || (v.len() >= 3 && low.chars().all(|c| c == 'x'))
        || v.chars().all(|c| c == '*')
        || STAND_INS.contains(&low.as_str());
    let boolean = matches!(
        low.as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "~"
    );
    let shaped = match kind {
        CredentialName::Password => true,
        CredentialName::Token => v.chars().count() >= 12 && v.parse::<f64>().is_err(),
    };
    !v.is_empty() && !boolean && !placeholder && shaped
}

/// Whether the file `abs` has a line `NAME=value` or `NAME: value` (after an optional `export`)
/// whose name names a credential ([`credential_name`]) and whose value looks like one
/// ([`credential_value`]). A file too big or not text counts as not.
fn sets_credential(abs: &Path) -> bool {
    let Ok(f) = std::fs::File::open(abs) else {
        return false;
    };
    let mut text = String::new();
    if f.take(CONFIG_READ).read_to_string(&mut text).is_err() {
        return false;
    }
    text.lines().any(|line| {
        let l = line.trim();
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        let Some(at) = l.find(['=', ':']) else {
            return false;
        };
        let (name, value) = (l[..at].trim(), l[at + 1..].trim());
        let ident = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
        ident && credential_name(name).is_some_and(|k| credential_value(value, k))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_line_counts_only_with_a_credential_name_and_value() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("app.yml");
        for (body, want) in [
            ("max_tokens: 1024\n", false),
            ("tokenizer: cl100k_base_tokenizer\n", false),
            ("api_token: ghx_placeholder_fake_value\n", true),
            ("api_token: placeholder\n", false),
            ("api_token: ghx0FAKE0VALUE0abcdef\n", true),
            ("storePassword=VALUE-S-FAKE-123456\n", true),
            ("storePassword=${STORE_PASSWORD}\n", false),
            ("db_password: \"\"\n", false),
            ("secret_enabled: true\n", false),
            ("aws_access_key_id = VALUE0FAKE0123456\n", true),
            ("keyboard_layout = us-international-x\n", false),
            ("password: short\n", true),
            ("password: s3cret99\n", true),
            ("storePassword=android1\n", true),
            ("password: ${DB_PASSWORD}\n", false),
            ("password: %(db_password)s\n", false),
            ("password: your_password\n", false),
            ("password: xxxxxx\n", false),
            ("password: 123456\n", true),
            ("pin: 1234\n", true),
            ("api_key: short-key\n", false),
            ("password: $uper$ecret1\n", true),
            (
                "password: $2b$12$abcdefghijklmnopqrstuv0123456789ABCDEFGHIJKLMNOPQRSTU\n",
                true,
            ),
            ("password: example123\n", true),
            ("password: Example#2024\n", true),
            ("password: $DB_PASSWORD\n", false),
            ("password: ${DB_PASSWORD:-dev}\n", true),
            ("password: ${DB_PASSWORD:-hunter2}\n", true),
            ("password: ${DB_PASSWORD:-}\n", false),
            ("password: ${DB_PASSWORD:?set it}\n", false),
            ("password: \"{{ db_password }}\"\n", false),
            ("password: <your password here>\n", false),
            ("password: changeme\n", false),
            ("password: CHANGEME\n", false),
            ("password: xxxx\n", false),
            ("password: ********\n", false),
            ("password: redacted\n", false),
            ("password: null\n", false),
            ("api_token: 123456789012345\n", false),
        ] {
            std::fs::write(&f, body).unwrap();
            assert_eq!(sets_credential(&f), want, "{body}");
        }
        assert_eq!(name_parts("storePassword"), ["store", "password"]);
        assert_eq!(name_parts("API_KEY"), ["api", "key"]);
    }

    fn put(p: &Path, body: &[u8], mode: u32) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn what_a_file_is() {
        let tmp = tempfile::tempdir().unwrap();
        let k = |rel: &str, body: &[u8], mode: u32| {
            let abs = tmp.path().join(rel);
            put(&abs, body, mode);
            let m = std::fs::metadata(&abs).unwrap();
            kind(&abs, Path::new(rel), &m)
        };
        const OPENSSH: &[u8] = b"-----BEGIN OPENSSH PRIVATE KEY-----\nb3Blbn\n";
        // Private and holding key material, or named like a key and looking like one: secrets.
        for body in [
            OPENSSH,
            b"# created\nAGE-SECRET-KEY-1QQQ\n",
            b"PuTTY-User-Key-File-3: ssh-ed25519\n",
            b"{\"private_key\": \"x\"}",
            b"{\"refresh_token\": \"x\"}",
            b"{\"access_token\": \"x\"}",
        ] {
            assert_eq!(k("a/config.yml", body, 0o600), Kind::Secret);
        }
        let token = b"FAKEKEYFAKEKEYFAKEKEYFAKEKEY0000";
        for name in [
            "a/x.key",
            "a/deploy_key",
            "a/deploy-key",
            "a/api_key",
            "a/apikey",
            "a/x.pem",
            "a/id_deploy",
            "a/api-token",
            "a/client_secret.txt",
            "a/credentials",
            "a/password.txt",
            "a/signing",
        ] {
            assert_eq!(k(name, token, 0o600), Kind::Secret, "{name}");
        }
        assert_eq!(k("a/signing", &[7u8; 64], 0o600), Kind::Secret, "raw bytes");
        // Named like a key without looking like one: maybe one.
        assert_eq!(
            k("a/token-notes.md", b"how the token is made", 0o600),
            Kind::Private
        );
        assert_eq!(
            k("a/api-token.txt", b"token: see the wiki page", 0o600),
            Kind::Private
        );
        // Not key names: `hotkeys.json` and the like are data when shared, but a private one
        // that is one bare token (or a few bytes that are not text) may be one whatever its name.
        for name in [
            "a/hotkeys.json",
            "a/keyboard.json",
            "a/monkey.png",
            "a/author.txt",
        ] {
            assert_eq!(k(name, token, 0o644), Kind::Data, "{name}");
            assert_eq!(k(name, token, 0o600), Kind::Private, "{name}");
            assert_eq!(k(name, b"{\"a\": 1}", 0o600), Kind::Data, "{name}");
        }
        assert_eq!(k("a/blob", &[7u8; 64], 0o600), Kind::Private, "raw bytes");
        // A private image, database or database log is not a raw key.
        assert_eq!(
            k("a/x.db-wal", b"\x37\x7f\x06\x82\0\0\x01", 0o600),
            Kind::Data
        );
        assert_eq!(
            k("a/p.png", b"\x89PNG\r\n\x1a\n\0\0\x01", 0o600),
            Kind::Data
        );
        // New key-like words: kept back whatever they hold.
        for name in [
            "a/auth.json",
            "a/creds.json",
            "a/oauth-state.json",
            "a/session.json",
            "a/cookies.txt",
            "a/jwt",
            "a/pass.txt",
            "a/pwd",
        ] {
            assert_eq!(
                k(name, b"{\"user\": \"me\", \"pass\": \"hunter2\"}", 0o600),
                Kind::Private,
                "{name}"
            );
        }
        // Readable by others and named like a key or holding one: maybe one.
        assert_eq!(k("a/deploy_key", OPENSSH, 0o644), Kind::Private);
        assert_eq!(k("a/notes.txt", OPENSSH, 0o640), Kind::Private);
        assert_eq!(k("a/api-token", token, 0o644), Kind::Private);
        assert_eq!(k("a/readme.md", b"hello", 0o644), Kind::Data);
        // Private data, unless it holds a credential.
        assert_eq!(
            k("a/state.bin", b"SQLite format 3\0rest", 0o600),
            Kind::Data
        );
        for name in [
            "a/cache.db",
            "a/x.sqlite",
            "a/run.log",
            "a/r.jsonl",
            "a/r.ndjson",
            "a/t.csv",
            "a/t.parquet",
        ] {
            assert_eq!(k(name, b"x", 0o600), Kind::Data, "{name}");
        }
        let mut big = vec![b'x'; 2 << 20];
        assert_eq!(k("a/big.yml", &big, 0o600), Kind::Data);
        // A credential deep in a big log (past the first read) is found.
        let at = (1 << 20) - 3;
        big[at..at + 12].copy_from_slice(b"Bearer ghp_x");
        assert_eq!(k("a/big.log", &big, 0o600), Kind::Private);
        assert_eq!(
            k("a/run.log", b"GET / Authorization: Bearer ghp_abc\n", 0o600),
            Kind::Private
        );
        assert_eq!(k("a/empty.lock", b"", 0o600), Kind::Data);
        // Any other private file goes: a mode says nothing of what a file holds.
        for name in ["a/config.yml", "a/config.json", "a/default.toml"] {
            assert_eq!(k(name, b"plain", 0o600), Kind::Data, "{name}");
        }
        // An app's state: a ledger, a cached page, a script that reads a password from the
        // environment. All private, all data.
        assert_eq!(
            k(
                "a/ledger/2026-11.json",
                b"{\"entries\": [{\"id\": 1, \"amount\": 12.5}]}",
                0o600
            ),
            Kind::Data
        );
        assert_eq!(
            k(
                "a/cache/pages/abc123.json",
                b"{\"url\": \"https://example.com/\", \"html\": \"<html><body>hi</body></html>\"}",
                0o600
            ),
            Kind::Data
        );
        assert_eq!(
            k(
                "a/bin/sync.sh",
                b"#!/bin/sh\nset -eu\ncurl -u \"user:$APP_PASSWORD\" https://example.com/sync\n",
                0o600
            ),
            Kind::Data
        );
        // A private key in a private file is still a secret; a token in a private one makes it maybe one.
        assert_eq!(k("a/ledger/x.json", OPENSSH, 0o600), Kind::Secret);
        assert_eq!(
            k("a/cache/req.json", b"{\"h\": \"Bearer ghp_abc\"}", 0o600),
            Kind::Private
        );
        let fake = "FAKEFAKEFAKEFAKEFAKEFAKE";
        for body in [
            format!("x = \"xoxb-{fake}\""),
            format!("x = \"xoxp-{fake}\""),
            format!("x = \"xoxa-{fake}\""),
            format!("x = \"xapp-{fake}\""),
            format!("x = \"sk-{fake}\""),
            format!("x = \"sk_live_{fake}\""),
            format!("x = \"github_pat_{fake}\""),
            format!("x = \"glpat-{fake}\""),
            // Any PEM block, past the first 4 KiB looked at for key material.
            format!("{}\n-----BEGIN CERTIFICATE-----\nMIIB\n", "x".repeat(5000)),
            format!("x = eyJ{fake}.{fake}.{fake}"),
            format!("x = gho_{fake}"),
            format!("x = ghu_{fake}"),
            format!("x = ghs_{fake}"),
            format!("x = ghr_{fake}"),
            format!("x = ya29.{fake}"),
            format!("x = AIza{fake}{fake}"),
            format!("x = npm_{fake}{fake}"),
            format!("x = hf_{fake}{fake}"),
            "x = ASIAFAKEFAKEFAKEFAKE".to_owned(),
            format!("x = \"xoxe-{fake}\""),
            // A JWT's usual header, cut short.
            "x = eyJhbGci".to_owned(),
            "x = eyJ0eXAi".to_owned(),
        ] {
            assert_eq!(
                k("a/state.json", body.as_bytes(), 0o600),
                Kind::Private,
                "{body}"
            );
            // Readable by others too.
            assert_eq!(
                k("a/shared.json", body.as_bytes(), 0o644),
                Kind::Private,
                "{body}"
            );
        }
        // JSON keys that name a credential, past the first 4 KiB.
        for key in [
            "access_token",
            "refresh_token",
            "client_secret",
            "id_token",
            "password",
            "api_key",
            "apiKey",
            "accessToken",
            "refreshToken",
            "clientSecret",
            "idToken",
        ] {
            let body = format!("{{\"pad\": \"{}\", \"{key}\": \"x\"}}", "x".repeat(5000));
            assert_eq!(
                k("a/state.json", body.as_bytes(), 0o600),
                Kind::Private,
                "{key}"
            );
            assert_eq!(
                k("a/state.json", body.as_bytes(), 0o644),
                Kind::Private,
                "{key}"
            );
        }
        // Words that only look like a marker's start are data.
        assert_eq!(
            k(
                "a/state.json",
                b"{\"disk-usage\": 3, \"task-list-for-the-week-ahead\": [], \"eyJ\": 1, \
                  \"shelf_of_books_on_the_wall_by_the_door\": 2, \"region\": \"EURASIA\"}",
                0o600
            ),
            Kind::Data
        );
        // A file that can't be read all through is never copied unchecked.
        let unreadable = tmp.path().join("a/locked.json");
        put(&unreadable, b"{}", 0o000);
        if std::fs::File::open(&unreadable).is_err() {
            let m = std::fs::metadata(&unreadable).unwrap();
            assert_eq!(
                kind(&unreadable, Path::new("a/locked.json"), &m),
                Kind::Private
            );
        }
        // Sensitive: a secret whatever its mode.
        assert_eq!(k("a/.env", b"A=1", 0o644), Kind::Secret);
        assert_eq!(k("a/id_rsa", b"x", 0o644), Kind::Secret);
    }
}
