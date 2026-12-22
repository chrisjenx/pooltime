//! What the files of a moved session hold: whether one git has no commit of is a secret, or may
//! hold one ([`checkout_secret`]), whether an edit to one git tracks adds one
//! ([`edit_adds_secret`]), and whether an earlier copy or a tool's output in the conversation
//! does ([`loose_secret`]). Such a file is never copied to the target; an env file's keys are
//! restored there from Bitwarden's Deploy collection ([`EnvNeed`], [`super::restore`]).
//!
//! What a credential looks like in text is config sync's rule
//! ([`crate::fleet::sync::each_secret`]), and besides, by the kind of file ([`Shape`]), the
//! weaker ones that only count where they are plainly values: `password: hunter2` in a config
//! file, not in prose. Nothing here returns or logs what it found.

use std::collections::BTreeSet;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fleet::agent::files::sensitive;
use crate::fleet::sync as rules;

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
/// too). `hotkeys.json`, `keyboard.json`, `monkey.png` and `author.txt` are not. In a document's
/// or picture's name ([`doc`]) the words that are as often its subject (`2026-session-move.md`,
/// `oauth.md`) don't count alone; `passwords.md` and `api-token.md` still do.
pub(super) fn key_like(rel: &Path) -> bool {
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
    const SUBJECTS: &[&str] = &[
        "session", "auth", "oauth", "cookie", "cookies", "jwt", "pass",
    ];
    let doc = doc(rel)
        || matches!(
            ext(rel).as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "pdf" | "mp4" | "mov"
        );
    EXT.iter().any(|e| n.ends_with(e))
        || n.starts_with("id_")
        || n.split(|c: char| !c.is_ascii_alphanumeric())
            .any(|p| PARTS.contains(&p) && !(doc && SUBJECTS.contains(&p)))
}

/// `rel`'s extension, lowercase.
fn ext(rel: &Path) -> String {
    rel.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Whether `rel` is a document written for people, by its extension.
fn doc(rel: &Path) -> bool {
    matches!(
        ext(rel).as_str(),
        "md" | "mdx" | "markdown" | "rst" | "adoc" | "org" | "html"
    )
}

/// Text that marks key material, looked for in every file's first bytes (a PEM block but a
/// public key's too).
const KEY_MATERIAL: &[&str] = &[
    "AGE-SECRET-KEY-",
    "PuTTY-User-Key-File",
    "\"private_key\"",
    "\"refresh_token\"",
    "\"access_token\"",
];

/// Text that marks a credential inside a file, looked for in all of it ([`marks`]).
const CREDENTIALS: &[&[u8]] = &[
    b"-----BEGIN",
    b"PRIVATE KEY",
    b"AGE-SECRET-KEY-",
    b"PuTTY-User-Key-File",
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
];

/// JSON keys that name a credential: one with a value written out marks a file of any kind
/// ([`marks`]).
const JSON_KEYS: &[&[u8]] = &[
    b"\"access_token\"",
    b"\"refresh_token\"",
    b"\"client_secret\"",
    b"\"private_key\"",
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

/// Hands each credential in `b` to `take` until it says one counts; whether one did. Those are
/// the [`CREDENTIALS`] (from the marker to its line's end, a PEM block with its body), a
/// [`JSON_KEYS`] key with its value, a token ([`TOKENS`]), an AWS key id (`ASIA` and 16
/// capitals or digits), a JWT (`eyJ…` then base64url, a dot, base64url, a dot) and what follows
/// `Bearer ` when it reads like a token (`Bearer <token>` does not).
///
/// With `prose` (code and documents, which name markers without holding a key), a marker alone
/// is nothing: a PEM private key counts with its body, tokens at their length.
fn marks(b: &[u8], prose: bool, take: &mut dyn FnMut(&str) -> bool) -> bool {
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
            return None;
        }
        let second = run(dot1 + 1);
        let dot2 = dot1 + 1 + second;
        (second >= 10 && b.get(dot2) == Some(&b'.')).then(|| dot2 + 1 + run(dot2 + 1))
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
        t[b'"' as usize] = true;
        t[b'B' as usize] = true;
        t[b'L' as usize] = true;
        t
    };
    // Where the credential starting at `i` ends, when one does.
    let end = |i: usize| -> Option<usize> {
        let at = &b[i..];
        let line = || i + at.iter().take(LINE).take_while(|c| **c != b'\n').count();
        if at.starts_with(b"-----BEGIN") {
            return if public_pem(at) {
                None
            } else if prose {
                pem_with_body(at).then(|| i + pem_len(at))
            } else {
                Some(i + pem_len(at))
            };
        }
        if !prose && CREDENTIALS.iter().any(|c| at.starts_with(c)) {
            return Some(line());
        }
        if at[0] == b'"' {
            let key = JSON_KEYS.iter().find(|k| at.starts_with(k))?;
            return json_value(&at[key.len()..]).map(|n| i + key.len() + n);
        }
        // `-----BEGIN` in base64.
        if at.starts_with(b"LS0tLS1CRUdJTi") {
            return wrapped_pem(at).then(line);
        }
        if at.starts_with(b"Bearer ") {
            let n = bearer(&at[7..]);
            return (n > 0).then_some(i + 7 + n);
        }
        if !word_start(i) {
            return None;
        }
        let token = TOKENS
            .iter()
            .any(|(p, min)| at.starts_with(p) && run(i + p.len()) >= *min)
            || (at.starts_with(b"ASIA") && aws(i));
        match token {
            // Past a dot too (`ya29.…`).
            true => Some(
                i + at
                    .iter()
                    .take_while(|c| key_char(**c) || **c == b'.')
                    .count(),
            ),
            false if at.starts_with(b"eyJ") => jwt(i),
            false => None,
        }
    };
    (0..b.len()).any(|i| {
        FIRST[b[i] as usize]
            && end(i).is_some_and(|e| take(&String::from_utf8_lossy(&b[i..e.min(b.len())])))
    })
}

/// The most of a line a marker takes as its credential.
const LINE: usize = 512;

/// Whether the PEM block `at` starts with is a public key's or a certificate's.
fn public_pem(at: &[u8]) -> bool {
    let line = &at[..at.len().min(80)];
    line[..].starts_with(b"-----BEGIN ")
        && line[11..]
            .windows(5)
            .position(|w| w == b"-----")
            .is_some_and(|n| {
                line[11..11 + n].ends_with(b"PUBLIC KEY")
                    || line[11..11 + n].ends_with(b"CERTIFICATE")
                    || line[11..11 + n].ends_with(b"PUBLIC KEY BLOCK")
            })
}

/// Whether `at` starts with a PEM private key in base64 (a kubeconfig's `client-key-data`).
fn wrapped_pem(at: &[u8]) -> bool {
    let n = at
        .iter()
        .take(64)
        .take_while(|c| c.is_ascii_alphanumeric() || b"+/".contains(c))
        .count();
    let text = std::str::from_utf8(&at[..n / 4 * 4]).unwrap_or("");
    n >= 40 && rules::decode(text).is_ok_and(|d| d.windows(11).any(|w| w == b"PRIVATE KEY"))
}

/// How long the PEM block `at` starts with is: its first line and the lines of base64 after it.
fn pem_len(at: &[u8]) -> usize {
    let mut n = 0;
    for (k, line) in at.split_inclusive(|c| *c == b'\n').enumerate() {
        let body = line
            .iter()
            .filter(|c| !c.is_ascii_whitespace() && !b"\"'+,\\-".contains(c))
            .all(|c| c.is_ascii_alphanumeric() || b"/=".contains(c));
        if k > 0 && !body {
            break;
        }
        n += line.len();
        if n >= 16 << 10 {
            break;
        }
    }
    n
}

/// Whether `at` starts with a PEM private key's header with key data after it (in code, past
/// the quotes, `\n`s and `+`s between).
fn pem_with_body(at: &[u8]) -> bool {
    let line = &at[..at.len().min(LINE)];
    let Some(close) = line[10..]
        .windows(5)
        .position(|w| w == b"-----")
        .map(|p| p + 15)
    else {
        return false;
    };
    let mut rest = &line[close..];
    while let Some(c) = rest.first() {
        if rest.starts_with(b"\\n") || rest.starts_with(b"\\r") {
            rest = &rest[2..];
        } else if c.is_ascii_whitespace() || b"\"'+,".contains(c) {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    line[..close].windows(7).any(|w| w == b"PRIVATE")
        && rest
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || b"+/=".contains(c))
            .count()
            >= 16
}

/// The length of `: "value"` (or `: 1234`) at the start of `at`, when the value is one written
/// out ([`credential_value`]).
fn json_value(at: &[u8]) -> Option<usize> {
    let text = String::from_utf8_lossy(&at[..at.len().min(8 << 10)]);
    let rest = text.trim_start().strip_prefix(':')?.trim_start();
    let value = match rest.strip_prefix('"') {
        Some(r) => &r[..r.find('"').unwrap_or(r.len())],
        None => {
            let n = rest.bytes().take_while(u8::is_ascii_digit).count();
            if n < 4 {
                return None;
            }
            &rest[..n]
        }
    };
    let used = value.as_ptr() as usize - text.as_ptr() as usize + value.len();
    credential_value(value, CredentialName::Password).then_some(used.min(at.len()))
}

/// How much of `at`, what follows `Bearer `, reads as a token: 12 characters or more with a
/// digit, or 32 without one; 0 for a stand-in or a word.
fn bearer(at: &[u8]) -> usize {
    let n = at
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || b"._~+/=-".contains(c))
        .count();
    let word = String::from_utf8_lossy(&at[..n]);
    let digit = word.bytes().any(|c| c.is_ascii_digit());
    let token = (digit && n >= 12) || n >= 32;
    if token && rules::candidate(&word).is_some() {
        n
    } else {
        0
    }
}

/// How the text of a file is read for credentials beyond the ones known by their own shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `NAME=value` and `name: value` lines ([`config_line`]).
    Config,
    /// `"name": "value"` pairs; in a translation file (`locales/de.json`) a plain word is a
    /// label, not a password.
    Json { labels: bool },
    /// `<name>value</name>` and attributes ([`xml_credential`]).
    Xml,
    /// Quoted text set to a name ([`assigned`]).
    Source,
    /// For people: only what config sync looks for.
    Doc,
    /// Anything else, the same.
    Plain,
}

/// The [`Shape`] of a file named `rel`.
fn shape(rel: &Path) -> Shape {
    let e = ext(rel);
    if config_shaped(rel) {
        return Shape::Config;
    }
    if doc(rel) {
        return Shape::Doc;
    }
    match e.as_str() {
        "json" | "jsonc" | "json5" => Shape::Json {
            labels: rel.components().any(|c| {
                matches!(
                    c.as_os_str()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .as_str(),
                    "locales" | "locale" | "i18n" | "lang" | "langs" | "translations" | "messages"
                )
            }),
        },
        "xml" | "config" | "plist" | "props" | "targets" | "csproj" => Shape::Xml,
        "gradle" | "groovy" | "tf" | "hcl" | "ps1" | "psm1" | "pl" | "r" | "jl" | "sql" => {
            Shape::Source
        }
        _ if source_code(rel) => Shape::Source,
        _ => Shape::Plain,
    }
}

/// The [`Shape`] of text whose file's name says nothing (a tool's output, say), by its start
/// `text`.
fn guess(text: &str) -> Shape {
    let t = text.trim_start();
    if t.starts_with(['{', '[']) && t.contains("\":") {
        return Shape::Json { labels: false };
    }
    if t.starts_with('<') {
        return Shape::Xml;
    }
    // Config when nearly every line reads as one of its lines: code has a `password: string;`.
    let (mut lines, mut config) = (0, 0);
    for l in t.lines().map(str::trim).filter(|l| !l.is_empty()) {
        lines += 1;
        let name = |n: &str| {
            let n = n
                .trim()
                .trim_start_matches("- ")
                .trim_start_matches("export ");
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.\"'".contains(c))
        };
        let code = l.ends_with([';', '{', '(', '}']);
        config += usize::from(
            l.starts_with(['#', '[', '-'])
                || (!code && l.split_once(['=', ':']).is_some_and(|(n, _)| name(n))),
        );
    }
    if lines > 0 && config * 4 >= lines * 3 {
        Shape::Config
    } else {
        Shape::Source
    }
}

/// Hands each credential in `text`, read as `shape`, to `take` until it says one counts;
/// whether one did.
fn text_credentials(text: &str, shape: Shape, take: &mut dyn FnMut(&str) -> bool) -> bool {
    let known = rules::each_secret(text, &mut |f| {
        // A session's id is a UUID beside `session`, in every log.
        let session = uuid(f.value) && f.name.to_ascii_lowercase().contains("session");
        // What code sets a name to without quotes is code (`token: Self::next_token`).
        let code = shape == Shape::Source
            && !f.name.is_empty()
            && (f.value.contains(char::is_whitespace)
                || (f.value.contains(['.', '_', ':', '&'])
                    && text[..f.value.as_ptr() as usize - text.as_ptr() as usize]
                        .ends_with(char::is_whitespace)));
        !session && !code && !placeholder(f.value) && !default_url(f.value) && take(f.value)
    });
    if known.is_some() || text.lines().any(|l| connection(l).is_some_and(&mut *take)) {
        return true;
    }
    match shape {
        Shape::Config => text.lines().any(|l| config_line(l, take)) || block_values(text).any(take),
        Shape::Json { labels } => rules::json_pairs(text).any(|(k, v)| {
            let word =
                !v.contains(char::is_whitespace) && !(labels && v.chars().all(char::is_alphabetic));
            word && sets(k, v) && take(v)
        }),
        Shape::Xml => xml_credential(text, take),
        Shape::Source => text.lines().any(|l| assigned(l, take)),
        Shape::Doc | Shape::Plain => false,
    }
}

/// Whether `v` is a UUID.
fn uuid(v: &str) -> bool {
    v.len() == 36
        && v.bytes().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The password in a database connection string on `line` (`Server=db;User Id=sa;Password=…;`).
fn connection(line: &str) -> Option<&str> {
    if !line.contains(';') {
        return None;
    }
    // Same lengths: ASCII case only.
    let low = line.to_ascii_lowercase();
    let whose = [
        "server=",
        "host=",
        "data source=",
        "uid=",
        "user id=",
        "user=",
        "username=",
    ];
    if !whose.iter().any(|w| low.contains(w)) {
        return None;
    }
    let at = ["password=", "pwd="]
        .iter()
        .find_map(|p| low.find(p).map(|i| i + p.len()))?;
    let v = &line[at..];
    let v = &v[..v.find([';', '"', '\'', '<', '&']).unwrap_or(v.len())];
    credential_value(v, CredentialName::Password).then_some(v)
}

/// Whether the last word or two of `name` name a credential (`dbPassword`, not
/// `passwordToggleTint`).
fn names_credential(name: &str) -> Option<CredentialName> {
    let p = name_parts(name);
    credential_name(&p[p.len().saturating_sub(2)..].join("_")).filter(|_| {
        p.last()
            .is_some_and(|l| credential_name(l).is_some() || l == "key")
    })
}

/// [`text_credentials`] of XML: `<password>…</password>`, `password="…"`, `<add key="DbPassword"
/// value="…"/>`, and a property list's `<key>ApiToken</key><string>…</string>`.
fn xml_credential(text: &str, take: &mut dyn FnMut(&str) -> bool) -> bool {
    let real = |name: &str, v: &str| {
        !v.trim_start().starts_with('@')
            && names_credential(name).is_some_and(|c| credential_value(v, c))
    };
    let mut plist_key = "";
    for part in text.split('<').skip(1) {
        let Some((tag, inner)) = part.split_once('>') else {
            continue;
        };
        let inner = inner.trim();
        let name = tag.split([' ', '\t', '\r', '\n', '/']).next().unwrap_or("");
        let name = name.rsplit(':').next().unwrap_or("");
        let attrs: Vec<(&str, &str)> = tag
            .split_once(char::is_whitespace)
            .map(|(_, a)| attributes(a))
            .unwrap_or_default();
        let attr = |n: &str| {
            attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(n))
                .map(|(_, v)| *v)
        };
        let label = attr("key").or_else(|| attr("name")).unwrap_or("");
        let hit = attrs.iter().any(|(k, v)| real(k, v) && take(v))
            || attr("value").is_some_and(|v| real(label, v) && take(v))
            || (real(name, inner) && take(inner))
            // `<string name="password">Passwort</string>` is a label: only a value like a key.
            || (names_credential(label).is_some() && rules::assigned_value(inner) && take(inner))
            || (name == "string" && real(plist_key, inner) && take(inner));
        if hit {
            return true;
        }
        if name == "key" {
            plist_key = inner;
        } else if !tag.starts_with('/') {
            plist_key = "";
        }
    }
    false
}

/// The `name="value"` pairs of a tag, namespaces dropped.
fn attributes(tag: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = tag;
    while let Some((name, after)) = rest.split_once('=') {
        let after = after.trim_start();
        let Some(q) = after.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            break;
        };
        let Some((value, next)) = after[1..].split_once(q) else {
            break;
        };
        let name = name.trim();
        out.push((name.rsplit(':').next().unwrap_or(name), value));
        rest = next;
    }
    out
}

/// Quoted text a line of code sets to a name of a credential's (`const dbPassword = 'hunter2'`,
/// `"token": "…"`, `password: &str = "…"`), when it looks like one: as config sync asks of an
/// assignment, or, for a password, letters and digits, 6 or more.
fn assigned(line: &str, take: &mut dyn FnMut(&str) -> bool) -> bool {
    let mut from = 0;
    while let Some(at) = line[from..].find(['"', '\'', '`']).map(|i| i + from) {
        let q = line.as_bytes()[at] as char;
        let Some(len) = line[at + 1..].find(q) else {
            from = at + 1;
            continue;
        };
        let (left, value) = (line[..at].trim_end(), &line[at + 1..at + 1 + len]);
        let sets = left.ends_with([':', '=']) && !left.ends_with("==") && !left.ends_with("!=")
            || left.ends_with("=>");
        if sets {
            let own = left.rsplit([';', '{', '(', ',']).next().unwrap_or(left);
            let weak = !value.contains(['-', ' ', ':', '/', '.'])
                && value.chars().any(|c| c.is_ascii_digit())
                && value.chars().any(|c| c.is_ascii_alphabetic())
                && rules::candidate(value).is_some();
            let named = !value.contains(char::is_whitespace)
                && own
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                    .filter(|n| rules::secret_key_name(n))
                    .any(|n| {
                        rules::assigned_value(value)
                            || (weak && credential_name(n) == Some(CredentialName::Password))
                    });
            if named && take(value) {
                return true;
            }
        }
        // A key's quotes are left whole; a value's are passed.
        from = at + 1 + len + 1;
    }
    false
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

/// What is judged: a file, or bytes git holds.
pub(super) struct Body<'a> {
    at: std::result::Result<&'a Path, &'a [u8]>,
    len: u64,
    /// No access for others: never known of bytes.
    private: bool,
    head: Vec<u8>,
}

impl<'a> Body<'a> {
    pub(super) fn file(abs: &'a Path, meta: &std::fs::Metadata) -> Body<'a> {
        Body {
            at: Ok(abs),
            len: meta.len(),
            private: meta.permissions().mode() & 0o077 == 0,
            head: head(abs),
        }
    }

    pub(super) fn bytes(b: &'a [u8]) -> Body<'a> {
        Body {
            at: Err(b),
            len: b.len() as u64,
            private: false,
            head: b[..b.len().min(HEAD)].to_vec(),
        }
    }

    fn open(&self) -> std::io::Result<Box<dyn Read + 'a>> {
        Ok(match self.at {
            Ok(p) => Box::new(std::fs::File::open(p)?),
            Err(b) => Box::new(b),
        })
    }

    fn whole(&self) -> std::io::Result<Vec<u8>> {
        let mut out = Vec::new();
        self.open()?.read_to_end(&mut out)?;
        Ok(out)
    }

    /// Whether it is public keys and certificates in PEM, and nothing else: no secret, whatever its name.
    fn public_key(&self) -> bool {
        if self.len > DATA_SIZE || !self.head.trim_ascii_start().starts_with(b"-----BEGIN") {
            return false;
        }
        let Ok(text) = self.whole().map(String::from_utf8) else {
            return false;
        };
        let Ok(text) = text else {
            return false;
        };
        let public = |r: &str| r.ends_with("PUBLIC KEY-----") || r.ends_with("CERTIFICATE-----");
        let mut inside = false;
        for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let ok = match (inside, l.strip_prefix("-----")) {
                (false, Some(r)) => r.starts_with("BEGIN ") && public(r),
                (true, Some(r)) => r.starts_with("END ") && public(r),
                (true, None) => l
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c)),
                (false, None) => l.starts_with('#'),
            };
            if !ok {
                return false;
            }
            if l.starts_with("-----") {
                inside = !inside;
            }
        }
        !inside
    }
}

/// The encoding of UTF-16 text by its first bytes: a byte order mark, or (as Windows tools also
/// write it) nearly every second byte zero. `Some(true)`: little-endian.
fn utf16(h: &[u8]) -> Option<bool> {
    if h.starts_with(&[0xff, 0xfe]) {
        return Some(true);
    }
    if h.starts_with(&[0xfe, 0xff]) {
        return Some(false);
    }
    let zeros = |odd: usize| h.iter().skip(odd).step_by(2).filter(|b| **b == 0).count();
    let (even, odd, half) = (zeros(0), zeros(1), h.len() / 2);
    if half < 8 {
        None
    } else if odd * 10 >= half * 7 && even * 20 <= half {
        Some(true)
    } else if even * 10 >= half * 7 && odd * 20 <= half {
        Some(false)
    } else {
        None
    }
}

/// How much is read at a time, and how much of it is read again with the next piece (a
/// credential over the edge).
const PIECE: usize = 1 << 20;
const OVERLAP: usize = 8 << 10;
/// The longest line read whole: a longer one is read in parts, overlapping as pieces do.
const LINE_MAX: usize = 4 << 20;

/// Hands each credential `r` holds, all of it, to `take` until it says one counts; whether one
/// did. `shape`: how its text is read (`None`: [`guess`]ed). Text in any ASCII-based encoding
/// is read (a byte that isn't UTF-8 never hides the rest), UTF-16 too; other binary data is
/// looked through for [`marks`] alone. Not found: what is inside a compressed store (gzip,
/// LevelDB, an archive) or split across an SQLite database's overflow pages.
fn credentials(
    r: &mut dyn Read,
    shape: Option<Shape>,
    take: &mut dyn FnMut(&str) -> bool,
) -> std::io::Result<bool> {
    let mut text: Vec<u8> = Vec::new();
    // Past the end of a wide piece, half a character.
    let mut odd: Vec<u8> = Vec::new();
    let mut kind: Option<(Option<bool>, bool, Shape)> = None;
    loop {
        let mut raw = std::mem::take(&mut odd);
        let read = (&mut *r).take(PIECE as u64).read_to_end(&mut raw)?;
        let done = read < PIECE;
        let (wide, binary, shape) = *kind.get_or_insert_with(|| {
            let h = &raw[..raw.len().min(HEAD)];
            let wide = utf16(h);
            let start = String::from_utf8_lossy(h);
            (
                wide,
                wide.is_none() && h.contains(&0),
                shape.unwrap_or_else(|| guess(&start)),
            )
        });
        // Where the bytes not looked through for a line end start.
        let new = text.len();
        match wide {
            Some(little) => {
                // Its bytes as they are too: what looks wide may be data.
                if marks(&raw, false, take) {
                    return Ok(true);
                }
                if raw.len() % 2 == 1 {
                    odd.extend(raw.pop());
                }
                let units = raw.as_chunks::<2>().0.iter().map(|c| match little {
                    true => u16::from_le_bytes(*c),
                    false => u16::from_be_bytes(*c),
                });
                let s: String = char::decode_utf16(units)
                    .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                    .filter(|c| !matches!(c, '\0' | '\u{feff}'))
                    .collect();
                text.extend_from_slice(s.as_bytes());
            }
            None => text.append(&mut raw),
        }
        // Whole lines, so no name or value is cut; a line too long is taken as it is.
        let upto = match text[new..].iter().rposition(|c| *c == b'\n') {
            Some(n) if !done => new + n + 1,
            None if !done && text.len() < LINE_MAX => continue,
            _ => text.len(),
        };
        let prose = !binary && matches!(shape, Shape::Source | Shape::Doc);
        if marks(&text[..upto], prose, take)
            || (!binary && text_credentials(&String::from_utf8_lossy(&text[..upto]), shape, take))
        {
            return Ok(true);
        }
        if done {
            return Ok(false);
        }
        let back = upto.saturating_sub(OVERLAP);
        let line = text[back..upto].iter().position(|c| *c == b'\n');
        let keep = match line {
            Some(n) if back > 0 && back + n + 1 < upto => back + n + 1,
            _ => back,
        };
        text.drain(..keep);
    }
}

/// Whether `body` (`rel` in the checkout) holds a credential anywhere ([`credentials`]). One
/// that can't be opened or read all through counts as holding one, and so does a file named as
/// config that isn't text: it is never copied unchecked.
fn holds_credentials(body: &Body<'_>, rel: &Path) -> bool {
    let h = &body.head;
    let text = !h.contains(&0) || utf16(h).is_some();
    if body.at.is_ok() && !ext(rel).is_empty() && config_shaped(rel) && !text {
        return true;
    }
    body.open()
        .and_then(|mut r| credentials(&mut r, Some(shape(rel)), &mut |_| true))
        .unwrap_or(true)
}

/// A file's first bytes as text: `None` when they are not, but for a character cut at the end
/// of a whole [`HEAD`].
fn head_text(h: &[u8]) -> Option<&str> {
    match std::str::from_utf8(h) {
        Ok(t) => Some(t),
        Err(e) if e.error_len().is_none() && h.len() == HEAD => {
            std::str::from_utf8(&h[..e.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
}

/// Whether a file's first bytes `h` hold [`KEY_MATERIAL`]. In code and documents, which only
/// name it as often, [`marks`] looks for a key instead.
fn key_material(h: &[u8], rel: &Path) -> bool {
    let h = String::from_utf8_lossy(h);
    !matches!(shape(rel), Shape::Source | Shape::Doc)
        && (KEY_MATERIAL.iter().any(|k| h.contains(k))
            || h.match_indices("-----BEGIN ")
                .any(|(i, _)| !public_pem(&h.as_bytes()[i..])))
}

/// Whether a file of any mode is nothing but a key, whatever its name: one word of 32 to 1024
/// hex or base64 characters that looks random, or exactly 16, 24, 32, 48 or 64 bytes that are
/// not text (the sizes of raw keys). Checksums and ids look the same, so not a file named like
/// one (`app.sha256`, `BUILD_ID`, `.revision`), nor 40 hex digits (a git commit's id).
fn lone_key(rel: &Path, h: &[u8], len: u64) -> bool {
    const SUMS: &[&str] = &[
        "sha",
        "sha1",
        "sha224",
        "sha256",
        "sha384",
        "sha512",
        "md5",
        "crc",
        "sum",
        "sums",
        "checksum",
        "checksums",
        "hash",
        "hashes",
        "digest",
        "etag",
        "fingerprint",
        "commit",
        "revision",
        "rev",
        "ref",
        "head",
        "version",
        "id",
        "uuid",
        "stamp",
        "lock",
        "integrity",
    ];
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let sum = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|p| SUMS.contains(&p));
    if sum || known_format(h) {
        return false;
    }
    let distinct = |b: &[u8]| b.iter().collect::<BTreeSet<_>>().len();
    match head_text(h) {
        Some(t) if !t.chars().any(|c| c.is_control() && !c.is_whitespace()) => {
            let t = t.trim();
            let hex = t.bytes().all(|c| c.is_ascii_hexdigit());
            len <= HEAD as u64
                && (32..=1024).contains(&t.len())
                && t.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"+/=_-".contains(&c))
                && t.bytes().any(|c| c.is_ascii_digit())
                && t.bytes().any(|c| c.is_ascii_alphabetic())
                && !uuid(t)
                && !(hex && t.len() == 40)
                && distinct(t.as_bytes()) >= if hex { 8 } else { 16 }
        }
        _ => matches!(len, 16 | 24 | 32 | 48 | 64) && distinct(h) * 2 >= h.len(),
    }
}

/// Whether a file's first bytes `h` (of a file `len` long) look like a raw key: up to 64 KiB of
/// bytes that are not text, or one word of 16 to 1024 key characters (hex, base64).
fn raw_key(h: &[u8], len: u64) -> bool {
    if len == 0 || len > DATA_SIZE || known_format(h) {
        return false;
    }
    let Some(text) = head_text(h) else {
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

/// What `body`, the file `rel` in the checkout, is ([`Body::public_key`]: data):
/// - a **secret** when [`sensitive`] matches it, or it is private (no group or other access)
///   and holds key material ([`KEY_MATERIAL`]), or is named like it ([`key_like`]) and looks
///   like a key ([`raw_key`]);
/// - **maybe one** when it is named like a key or holds key material but is not one of those
///   (readable by others, or not key-shaped), when it is private and looks like a raw key
///   whatever its name, or when it is nothing but a key ([`lone_key`]) or holds a credential
///   anywhere ([`holds_credentials`]), whatever its mode;
/// - else **data**, whatever its mode.
fn kind(body: &Body<'_>, rel: &Path) -> Kind {
    if body.public_key() {
        return Kind::Data;
    }
    if sensitive(rel) {
        return Kind::Secret;
    }
    let (private, h) = (body.private, &body.head);
    let material = key_material(h, rel);
    let named = key_like(rel);
    let raw = raw_key(h, body.len);
    if private && (material || (named && raw)) {
        return Kind::Secret;
    }
    // Named like a key, or holding key material, but not a key file anyone keeps private. Also a
    // private file shaped like a raw key, whatever its name, or any file holding a credential:
    // no list of markers knows every format.
    if named
        || material
        || (private && raw)
        || lone_key(rel, h, body.len)
        || holds_credentials(body, rel)
    {
        Kind::Private
    } else {
        Kind::Data
    }
}

/// What a file of a moved session's checkout that git has no commit of is, for the whole-tree
/// gather ([`super::tree`]): [`kind`] in full (the name alone, key material, a raw key, and a
/// credential anywhere in it, read as its kind of file is: [`Shape`]). `Some(true)`: a secret,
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
    new_secret(&Body::file(abs, meta), rel, ignored)
}

/// [`checkout_secret`] of any `body`.
pub(super) fn new_secret(body: &Body<'_>, rel: &Path, ignored: bool) -> Option<bool> {
    match kind(body, rel) {
        Kind::Secret => Some(true),
        Kind::Private if !ignored && source_code(rel) && !holds_key(body, rel) => None,
        Kind::Private => Some(false),
        Kind::Data => None,
    }
}

/// Whether `rel`, named like a key, is code, a style sheet or a picture all the same.
fn code_or_picture(rel: &Path) -> bool {
    source_code(rel)
        || shape(rel) == Shape::Source
        || matches!(
            ext(rel).as_str(),
            "sh" | "bash"
                | "zsh"
                | "css"
                | "scss"
                | "less"
                | "graphql"
                | "proto"
                | "svg"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "webp"
        )
}

/// Whether `rel`, named like a key, is data whose values are read by their names (JSON, YAML,
/// TOML, XML), or a test's snapshot.
fn by_kind(rel: &Path) -> bool {
    matches!(shape(rel), Shape::Json { .. } | Shape::Xml)
        || matches!(ext(rel).as_str(), "yml" | "yaml" | "toml" | "snap")
}

/// Whether `body`, the file `rel` in the checkout, which HEAD has with the content `base`,
/// holds a secret that `base` does not: what is there already moves with the commits and never
/// counts, wherever the edit puts it. A file that is a secret by its name (a tracked `.env` or
/// `db_password.txt`; not code, a document or data named like one, whose content is read by its
/// kind) counts any line changed but blank ones and comments; one that can't be read counts.
pub(super) fn edit_adds_secret(body: &Body<'_>, rel: &Path, base: &[u8]) -> bool {
    if body.public_key() {
        return false;
    }
    if sensitive(rel) || (key_like(rel) && !doc(rel) && !code_or_picture(rel) && !by_kind(rel)) {
        let Ok(now) = body.whole() else {
            return true;
        };
        if now == base {
            return false;
        }
        let (Ok(now), Ok(base)) = (std::str::from_utf8(&now), std::str::from_utf8(base)) else {
            return true;
        };
        let had: BTreeSet<&str> = base.lines().map(str::trim).collect();
        if now
            .lines()
            .map(str::trim)
            .any(|l| !l.is_empty() && !l.starts_with('#') && !had.contains(l))
        {
            return true;
        }
    }
    let h = &body.head;
    let key = lone_key(rel, h, body.len) || (key_like(rel) && raw_key(h, body.len));
    if key && h.trim_ascii() != base.trim_ascii() {
        return true;
    }
    let as_ = Some(shape(rel));
    let mut had: BTreeSet<String> = BTreeSet::new();
    let _ = credentials(&mut &*base, as_, &mut |v| {
        had.insert(v.trim().to_owned());
        false
    });
    body.open()
        .and_then(|mut r| credentials(&mut r, as_, &mut |v| !had.contains(v.trim())))
        .unwrap_or(true)
}

/// The biggest file [`loose_secret`] reads as an env file.
const ENV_MAX: u64 = 1 << 20;

/// Whether a file of the conversation (an earlier copy of a file the session edited, a tool's
/// output) holds a secret. Its own name says nothing, so it goes by its content: one that reads
/// as an env file is one. `was`: the path of the file it is a copy of, when that is known.
pub(super) fn loose_secret(abs: &Path, was: Option<&Path>) -> bool {
    if was.is_some_and(sensitive) {
        return true;
    }
    let Ok(m) = std::fs::metadata(abs) else {
        return true;
    };
    let env = m.len() <= ENV_MAX
        && std::fs::read(abs)
            .is_ok_and(|b| crate::secrets::envfile::is_env_file(&String::from_utf8_lossy(&b)));
    let body = Body::file(abs, &m);
    let h = &body.head;
    let unnamed = Path::new("");
    env || lone_key(was.unwrap_or(unnamed), h, m.len())
        || match was {
            Some(w) => key_material(h, w) || holds_credentials(&body, w),
            None => std::fs::File::open(abs)
                .and_then(|mut f| credentials(&mut f, None, &mut |_| true))
                .unwrap_or(true),
        }
}

/// Whether the file `abs` starts like a program or a compiled library.
pub(super) fn compiled(abs: &Path) -> bool {
    const MAGIC: &[&[u8]] = &[
        b"\x7fELF",
        b"\xcf\xfa\xed\xfe",
        b"\xce\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"!<arch>",
    ];
    let h = head(abs);
    MAGIC.iter().any(|m| h.starts_with(m))
}

/// Whether `rel` is a source file by its extension.
pub(super) fn source_code(rel: &Path) -> bool {
    const EXT: &[&str] = &[
        "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "go", "kt", "kts", "java", "swift",
        "m", "mm", "c", "cc", "cpp", "h", "hpp", "cs", "rb", "php", "ex", "exs", "erl", "dart",
        "scala", "clj", "hs", "zig", "lua", "vue", "svelte",
    ];
    rel.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXT.contains(&e))
}

/// Whether `body` holds key material in its first bytes, looks like a raw key, or holds
/// a credential anywhere: what makes a file a secret besides its name.
fn holds_key(body: &Body<'_>, rel: &Path) -> bool {
    let h = &body.head;
    key_material(h, rel)
        || (body.private && raw_key(h, body.len))
        || lone_key(rel, h, body.len)
        || holds_credentials(body, rel)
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
/// token. `max_tokens` and `keyboard_layout` are neither, nor is a name that says something
/// about one (`secretName`, `password_file`, `token_ttl`).
fn credential_name(name: &str) -> Option<CredentialName> {
    const PASSWORD: &[&str] = &["password", "passwd", "pwd", "pass", "secret", "pin"];
    const TOKEN: &[&str] = &["token", "apikey", "credential", "credentials"];
    const TWO: &[[&str; 2]] = &[["api", "key"], ["private", "key"], ["access", "key"]];
    const ABOUT: &[&str] = &[
        "name", "names", "file", "path", "dir", "ref", "type", "length", "count", "ttl", "timeout",
        "expiry", "enabled", "policy",
    ];
    let p = name_parts(name);
    if p.last().is_some_and(|x| ABOUT.contains(&x.as_str())) {
        return None;
    }
    if p.iter().any(|x| PASSWORD.contains(&x.as_str())) {
        return Some(CredentialName::Password);
    }
    let token = p.iter().any(|x| TOKEN.contains(&x.as_str()))
        || p.windows(2)
            .any(|w| TWO.iter().any(|t| w[0] == t[0] && w[1] == t[1]));
    token.then_some(CredentialName::Token)
}

/// Whether `v` is a template reference standing for the whole value: `$NAME`, `${NAME}`,
/// `${NAME:-}`, `${NAME:?message}`, `%(name)s`, `{{ name }}`, `${{ secrets.NAME }}` or `<…>`;
/// `${NAME:-hunter2}` is
/// not (its default is a value). `$uper$ecret1` or a `$2b$12$…` hash is
/// not.
fn template_value(v: &str) -> bool {
    fn ident(s: &str) -> bool {
        let mut c = s.chars();
        c.next()
            .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
            && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }
    // A GitHub Actions expression, with no text of its own.
    if let Some(inner) = v.strip_prefix("${{").and_then(|r| r.strip_suffix("}}")) {
        return !inner.trim().is_empty() && !inner.contains(['{', '}', '\'', '"']);
    }
    if let Some(inner) = v.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
        let end = inner
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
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
                    (!word.contains(['{', '}', '$']) && (word.is_empty() || op.ends_with('?')))
                        || placeholder(word)
                });
        // Dotted too: Maven's and Spring's `${env.DB_PASSWORD}`. A shell's `${1:-}` as well.
        let positional = !name.is_empty() && name.bytes().all(|c| c.is_ascii_digit());
        return (positional || name.split('.').all(ident)) && default_ok;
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

/// Words that stand in for a password, or are a development server's well-known default: no
/// secret as a whole value; any extra character makes one.
const STAND_INS: &[&str] = &[
    "changeme",
    "change_me",
    "change-me",
    "example",
    "password",
    "passwd",
    "pass",
    "secret",
    "your_password",
    "your-password",
    "<redacted>",
    "redacted",
    "todo",
    "none",
    "null",
    "nil",
    "undefined",
    "placeholder",
    "inherit",
    "postgres",
    "postgresql",
    "mysql",
    "mariadb",
    "mongo",
    "redis",
    "rabbitmq",
    "minio",
    "minioadmin",
    "guest",
    "test",
    "testing",
    "root",
    "admin",
    "user",
    "dev",
    "development",
    "local",
    "default",
    "demo",
    "dummy",
    "fake",
    "sample",
];

/// Whether `v` stands for a value set elsewhere, whole: a [`template_value`], or a shell's
/// `$1`, or one `$(command)` or `$((sum))` (Kubernetes' `$(NAME)` too) with no value written
/// out in it ([`literal_in`]).
fn placeholder(v: &str) -> bool {
    let positional = v.strip_prefix('$').is_some_and(|r| {
        r.len() == 1
            && r.bytes()
                .all(|c| c.is_ascii_digit() || b"@*#?".contains(&c))
    });
    template_value(v) || positional || command(v).is_some_and(|c| !c.is_empty() && !literal_in(c))
}

/// The command `v` is, when it is one and nothing else: `$(…)`, balanced, or `` `…` ``.
fn command(v: &str) -> Option<&str> {
    if let Some(c) = v.strip_prefix('`').and_then(|r| r.strip_suffix('`')) {
        return (!c.contains('`')).then_some(c);
    }
    let inner = v.strip_prefix("$(")?;
    let (mut depth, mut quote) = (1, None);
    for (i, c) in inner.char_indices() {
        match (quote, c) {
            (Some(q), _) => quote = (q != c).then_some(q),
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (i + 1 == inner.len()).then_some(&inner[..i]);
        }
    }
    None
}

/// Whether the shell command `c` has a value written out in it: a word that looks like one, or
/// anything but a reference given to `echo` or `printf`, or with `<<<`.
fn literal_in(c: &str) -> bool {
    // A name (Kubernetes' `$(DB_PASSWORD1)`).
    if c.bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return false;
    }
    let spaced = c
        .replace('|', " | ")
        .replace(';', " ; ")
        .replace("<<<", " <<< ");
    let mut given = false;
    for word in spaced.split_whitespace() {
        let w = word.trim_matches(['"', '\'', '(', ')']);
        if matches!(word, "|" | ";" | "&&") || word.contains('>') {
            given = false;
        } else if word == "<<<" || matches!(w.rsplit('/').next(), Some("echo" | "printf")) {
            given = true;
        } else if given {
            let option = w.starts_with('-') && w.len() <= 3;
            let format = w.replace("%s", "").replace("\\n", "").is_empty();
            if !option && !format && !placeholder(w) {
                return true;
            }
        } else if w
            .split('=')
            .any(|p| rules::assigned_value(p) && !(p.starts_with("sha") && p.ends_with("sum")))
        {
            return true;
        }
    }
    false
}

/// Whether `v` is a URL whose password is one of the [`STAND_INS`]
/// (`postgres://postgres:postgres@localhost`).
fn default_url(v: &str) -> bool {
    v.split_once("://")
        .and_then(|(_, r)| r.split(['/', '?', '#']).next())
        .and_then(|a| a.rsplit_once('@'))
        .and_then(|(u, _)| u.split_once(':'))
        .is_some_and(|(_, p)| STAND_INS.contains(&p.to_ascii_lowercase().as_str()))
}

/// Whether `v` names a secret kept elsewhere (`my-tls-secret`): two to four lowercase words
/// joined by dashes, the last saying so. `blue-key-horse-staple` is a passphrase.
fn secret_ref(v: &str) -> bool {
    const SAYS: &[&str] = &[
        "secret",
        "secrets",
        "tls",
        "cert",
        "certs",
        "credential",
        "credentials",
        "creds",
    ];
    let words: Vec<&str> = v.split('-').collect();
    (2..=4).contains(&words.len())
        && words.last().is_some_and(|w| SAYS.contains(w))
        && words
            .iter()
            .all(|w| !w.is_empty() && w.bytes().all(|c| c.is_ascii_lowercase()))
}

/// Whether a value set in a config file under a credential name of kind `kind` looks like a
/// real one. Not one: an empty value, a boolean, a whole [`placeholder`], only `x`s, `*`s or
/// dots, exactly (any case) one of the [`STAND_INS`], or the name of a secret
/// ([`secret_ref`]). A password (any length) counts when it is a number of 4 digits or more
/// too; a token needs 12 characters and not to be a number.
fn credential_value(v: &str, kind: CredentialName) -> bool {
    let v = v
        .trim()
        .trim_end_matches(',')
        .trim_matches(|c| c == '"' || c == '\'');
    let low = v.to_ascii_lowercase();
    let placeholder = placeholder(v)
        || secret_ref(v)
        || (v.len() < 4 && v.bytes().all(|c| c.is_ascii_digit()))
        || (v.len() >= 3 && low.chars().all(|c| c == 'x'))
        || v.chars().all(|c| matches!(c, '*' | '.' | '\u{2026}'))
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

/// The name and value of a config file's line `NAME=value` or `NAME: value` (after an optional
/// `export`, `ENV` or `ARG`), and whether a colon sets it.
fn setting(line: &str) -> Option<(&str, &str, bool)> {
    let l = line.trim();
    let l = ["export ", "ENV ", "ARG ", "- "]
        .iter()
        .find_map(|p| l.strip_prefix(p))
        .unwrap_or(l)
        .trim_start();
    let at = l.find(['=', ':'])?;
    // Make's `:=`, `::=`, `?=` and `+=` too.
    let (len, colon) = match &l[at..] {
        r if r.starts_with("::=") => (3, false),
        r if r.starts_with(":=") => (2, false),
        r => (1, r.starts_with(':')),
    };
    let name = l[..at].trim_end_matches(['?', '+']);
    let name = name.trim().trim_matches(['"', '\'']);
    let ident = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
    ident.then(|| (name, l[at + len..].trim(), colon))
}

/// What follows the first command of a line ([`first_command`]).
enum Next<'a> {
    End,
    Comment(&'a str),
    /// Past a `;`, `&&` or `||`.
    More(&'a str),
}

/// The first command of a shell's line, and what follows it; any other config's line is one
/// command and maybe a comment. One with an open quote or bracket is taken whole.
fn first_command(l: &str) -> (&str, Next<'_>) {
    let b = l.as_bytes();
    let (mut quote, mut depth) = (0u8, 0usize);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' && quote != b'\'' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
        } else {
            match c {
                b'\\' => i += 1,
                b'"' | b'\'' | b'`' => quote = c,
                b'(' | b'{' if depth > 0 || (i > 0 && b[i - 1] == b'$') => depth += 1,
                b')' | b'}' if depth > 0 => depth -= 1,
                b'#' if depth == 0 && i > 0 && b[i - 1].is_ascii_whitespace() => {
                    return (l[..i].trim_end(), Next::Comment(&l[i + 1..]))
                }
                b';' if depth == 0 => return (l[..i].trim_end(), Next::More(&l[i + 1..])),
                b'&' | b'|' if depth == 0 && b.get(i + 1) == Some(&c) => {
                    return (l[..i].trim_end(), Next::More(&l[i + 2..]))
                }
                _ => {}
            }
        }
        i += 1;
    }
    (l, Next::End)
}

/// Hands each credential ([`sets`]) a config file's line sets ([`setting`]) to `take` until it
/// says one counts; whether one did. A reference hides nothing beside it: the line's other
/// commands and its comment are read too.
fn config_line(line: &str, take: &mut dyn FnMut(&str) -> bool) -> bool {
    let mut l = line;
    loop {
        let (own, next) = first_command(l);
        if let Some((name, value, colon)) = setting(own) {
            // YAML's own tags say how to read the value (`!!str x`); another's (`!vault x`,
            // `!Ref Name`), an alias or the start of a block ([`block_values`]) say it is
            // elsewhere.
            let value = match value.strip_prefix("!!").filter(|_| colon) {
                Some(tagged) => tagged
                    .split_once(char::is_whitespace)
                    .map_or("", |(_, v)| v.trim()),
                None => value,
            };
            let elsewhere = colon
                && ((value.starts_with('!')
                    && value.contains(' ')
                    && !value.split_whitespace().any(rules::assigned_value))
                    || value.strip_prefix('*').is_some_and(|r| {
                        r.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                    })
                    || block_start(value));
            if !elsewhere && sets(name, value) {
                if take(value) {
                    return true;
                }
            } else {
                match next {
                    // `$X;hunter2` may be one value where no shell reads it.
                    Next::More(r) if !r.is_empty() && !r.starts_with([' ', '\t', ';']) => {
                        let at = value.as_ptr() as usize - l.as_ptr() as usize;
                        let run = l[at..].split_whitespace().next().unwrap_or("");
                        if !value.is_empty() && sets(name, run) && take(run) {
                            return true;
                        }
                    }
                    Next::Comment(c)
                        if credential_name(name).is_some()
                            && c.split_whitespace().any(|w| commented_value(w) && take(w)) =>
                    {
                        return true
                    }
                    _ => {}
                }
            }
        }
        match next {
            Next::More(r) => l = r,
            _ => return false,
        }
    }
}

/// Whether a word of the comment beside a credential's name looks like its value: 7 characters
/// or more with letters and digits.
fn commented_value(w: &str) -> bool {
    rules::assigned_value(w)
        || rules::candidate(w).is_some_and(|v| {
            v.len() >= 7
                && v.bytes().any(|c| c.is_ascii_digit())
                && v.bytes().any(|c| c.is_ascii_alphabetic())
                && v.bytes().all(|c| c.is_ascii_alphanumeric())
        })
}

/// Whether `v` is only the start of a YAML block (`|`, `>-`).
fn block_start(v: &str) -> bool {
    v.strip_prefix(['|', '>'])
        .is_some_and(|r| r.len() <= 2 && r.bytes().all(|c| b"+-123456789".contains(&c)))
}

/// The first line of each YAML block set to a credential's name (`api_key: |`, the key below),
/// when it looks like one.
fn block_values(text: &str) -> impl Iterator<Item = &str> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut lines = text.lines().peekable();
    std::iter::from_fn(move || loop {
        let line = lines.next()?;
        let Some((name, value, true)) = setting(line) else {
            continue;
        };
        if !block_start(value) {
            continue;
        }
        while lines.next_if(|l| l.trim().is_empty()).is_some() {}
        if let Some(first) = lines.peek().filter(|l| indent(l) > indent(line)) {
            if sets(name, first.trim()) {
                return Some(first.trim());
            }
        }
    })
}

/// Whether `name` set to `value` is a credential ([`credential_name`], [`credential_value`]).
/// Not a dependency named with such a word (`pin-project = "1.1"`, `password-hash = { … }`)
/// or a setting (`pass_by_value = "warn"`): where the name does not end with the word, it
/// takes a digit among other characters, and no version.
fn sets(name: &str, value: &str) -> bool {
    let v = value.trim_matches(['"', '\'']);
    let bare = v.trim_start_matches(['^', '~', '=', '>', '<', ' ']);
    let version = bare.starts_with(['{', '['])
        || bare.chars().all(|c| c.is_ascii_digit() || c == '.')
        || bare.split_once('.').is_some_and(|(major, rest)| {
            !major.is_empty()
                && major.bytes().all(|c| c.is_ascii_digit())
                && rest.starts_with(|c: char| c.is_ascii_digit() || c == 'x')
                && rest
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
        });
    let plain = version && !v.starts_with("{{") || !v.contains(|c: char| c.is_ascii_digit());
    if plain && names_credential(name).is_none() {
        return false;
    }
    credential_name(name).is_some_and(|k| credential_value(value, k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_line_counts_only_with_a_credential_name_and_value() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("app.yml");
        let sets_credential = |p: &Path| {
            let text = std::fs::read_to_string(p).unwrap();
            text.lines().any(|l| config_line(l, &mut |_| true))
        };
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
            kind(&Body::file(&abs, &m), Path::new(rel))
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
            format!(
                "{}\n-----BEGIN {}-----\nMIIB\n",
                "x".repeat(5000),
                ["PRIVATE", "KEY"].join(" ")
            ),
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
                kind(&Body::file(&unreadable, &m), Path::new("a/locked.json")),
                Kind::Private
            );
        }
        // Sensitive: a secret whatever its mode.
        assert_eq!(k("a/.env", b"A=1", 0o644), Kind::Secret);
        assert_eq!(k("a/id_rsa", b"x", 0o644), Kind::Secret);
    }

    /// A made-up random-looking run, put together here so no commit holds it whole.
    fn run() -> String {
        ["Zq8Rt2Lm", "9Xw3Vb7N", "k1Ps5Yc6"].concat()
    }

    #[test]
    fn credentials_in_common_files_are_found_and_ordinary_data_is_not() {
        let tmp = tempfile::tempdir().unwrap();
        let held = |rel: &str, body: &[u8]| {
            let abs = tmp.path().join(rel);
            put(&abs, body, 0o644);
            let m = std::fs::metadata(&abs).unwrap();
            checkout_secret(&abs, Path::new(rel), &m, true).is_some()
        };
        let r = run();
        let pem = format!("-----BEGIN {} KEY-----\n{r}\n", "PRIVATE");
        let wide = |le: bool| -> Vec<u8> {
            let b = |u: u16| if le { u.to_le_bytes() } else { u.to_be_bytes() };
            std::iter::once(0xfeff)
                .chain(pem.encode_utf16())
                .flat_map(b)
                .collect()
        };
        let latin1 = [b"# caf\xe9\nstorePassword=".as_slice(), b"hunter2\n"].concat();
        let late = format!("{}\ndb_password: hunter2\n", "a: 1\n".repeat(300_000));
        let hex: String = (0..32u32)
            .map(|i| format!("{:02x}", (i * 37 + 11) % 256))
            .collect();
        for (rel, body) in [
            ("a/conf.json", b"{\"db_password\": \"hunter2\"}".to_vec()),
            (
                "a/conf.json",
                format!("{{\"token\": \"{r}\"}}").into_bytes(),
            ),
            (
                "a/app.json",
                b"{\"db\": \"Server=db;User Id=sa;Password=hunter;\"}".to_vec(),
            ),
            (
                "a/settings.xml",
                b"<server><password>hunter2</password></server>".to_vec(),
            ),
            (
                "a/web.config",
                b"<add key=\"DbPassword\" value=\"hunter2\"/>".to_vec(),
            ),
            ("a/db.py", b"DB_PASSWORD = \"hunter2\"\n".to_vec()),
            ("a/db.ts", b"const dbPassword = 'hunter2';\n".to_vec()),
            (
                "a/run.txt",
                format!("postgres://app:{r}@db.example.com/x").into_bytes(),
            ),
            (
                "a/pay.rb",
                format!("KEY = '{}{r}'", "sk_test_").into_bytes(),
            ),
            (
                "a/pay.rb",
                format!("KEY = '{}{r}'", "rk_live_").into_bytes(),
            ),
            ("a/wide.txt", wide(true)),
            ("a/wide.txt", wide(false)),
            ("a/gradle.properties", latin1),
            ("a/big.yml", late.into_bytes()),
            ("a/conf.yml", b"a: 1\0\0\0b".to_vec()),
            ("a/blob", hex.clone().into_bytes()),
            (
                "a/blob.bin",
                (0..32u32).map(|i| (i * 37 + 200) as u8).collect(),
            ),
        ] {
            assert!(
                held(rel, &body),
                "{rel}: {}",
                String::from_utf8_lossy(&body[..body.len().min(80)])
            );
        }
        let sha40 = &hex[..40];
        for (rel, body) in [
            (
                "a/conf.json",
                "{\"db_password\": \"${DB_PASSWORD}\", \"max_tokens\": 5}".to_owned(),
            ),
            (
                "a/schema.json",
                "{\"properties\": {\"password\": {\"type\": \"string\"}}}".to_owned(),
            ),
            (
                "a/package-lock.json",
                format!("{{\"integrity\": \"sha512-{r}{r}==\"}}"),
            ),
            ("a/Cargo.lock", format!("checksum = \"{hex}\"\n")),
            (
                "a/runs.jsonl",
                "{\"session\": \"8e1b4946-9a00-4707-9744-fc42659b67c7\"}".to_owned(),
            ),
            ("a/app.sha256", hex.clone()),
            ("a/REVISION", sha40.to_owned()),
            ("a/head.txt", sha40.to_owned()),
            (
                "a/pom.xml",
                "<password>${env.PASSWORD}</password>".to_owned(),
            ),
            (
                "a/form.html",
                "<input type=\"password\" name=\"password\">".to_owned(),
            ),
            (
                "a/form.tsx",
                "getByLabel(\"password\"); type P = { password: string }".to_owned(),
            ),
            (
                "a/ci.yml",
                "token: ${{ secrets.GITHUB_TOKEN }}\n".to_owned(),
            ),
            ("a/k8s.yml", "secretName: web-tls\n".to_owned()),
            (
                "a/Cargo.toml",
                "pass_by_value = \"warn\"\npin-project = \"1.1\"\npassword-hash = { version = \"0.5\" }\n".to_owned(),
            ),
            (
                "a/lex.rs",
                "Lexer { token: Self::next_token2_of_line, auth: DOT11_AUTH_ALGORITHM }".to_owned(),
            ),
            ("a/session-detail.png", "\u{89}PNG".to_owned()),
            ("a/doc.yml", "api:\n  password: \"…\"\n".to_owned()),
            (
                "a/pem.rs",
                format!("const B: &str = \"-----BEGIN {} KEY-----\";", "PRIVATE"),
            ),
        ] {
            assert!(!held(rel, body.as_bytes()), "{rel}: {body}");
        }
    }

    fn says(rel: &str, body: &str) -> bool {
        let tmp = tempfile::tempdir().unwrap();
        let abs = tmp.path().join("f");
        put(&abs, body.as_bytes(), 0o644);
        let m = std::fs::metadata(&abs).unwrap();
        checkout_secret(&abs, Path::new(rel), &m, true).is_some()
    }

    #[test]
    fn values_that_hold_no_secret_do_not_count() {
        for (rel, body) in [
            (
                "a.sh",
                "password=$(op read x)\npass=\"$1\"; shift\npass=\"$2\" || exit 1\n",
            ),
            ("a.sh", "pass=${1:-}\nPASS=$((PASS + 1))\npass=0\n"),
            (
                "a.yml",
                "password: $(DB_PASSWORD)\nsecret: my-tls-secret\nsecret: inherit\n",
            ),
            (
                "a.yml",
                "password: !vault x\nother:\n  password: *default\n",
            ),
            (
                "a.yml",
                "db:\n  password: postgres\n  root_password: root\n",
            ),
            (
                "package.json",
                "{\"password-validator\": \"^5.3.0\", \"a\": 1}",
            ),
            ("a.json", "{\"password\": \"postgres\"}"),
            ("a.txt", "postgres://postgres:postgres@localhost/db"),
            ("a.yml", "url: postgres://postgres:postgres@localhost/db\n"),
        ] {
            assert!(!says(rel, body), "{rel}: {body}");
        }
        for (rel, body) in [
            ("a.properties", "password=!hunter2\n"),
            ("a.properties", "password=*hunter2\n"),
            ("a.yml", "password: postgres1\n"),
            ("a.yml", "secret: hunter2\n"),
            ("a.yml", "secret: correct-horse-battery\n"),
            ("a.sh", "pass=hunter2; shift\n"),
            ("a.json", "{\"db_password\": \"5.3.0\"}"),
        ] {
            assert!(says(rel, body), "{rel}: {body}");
        }
    }

    #[test]
    fn public_keys_do_not_count_and_wrapped_private_ones_do() {
        let r = run();
        let block = |label: &str| format!("-----BEGIN {label}-----\n{r}\n-----END {label}-----\n");
        let public = block("PUBLIC KEY");
        for rel in ["k.pub.pem", "k.pem", "k.txt", "install.sh"] {
            assert!(!says(rel, &public), "{rel}");
        }
        let private = block(&["PRIVATE", "KEY"].join(" "));
        assert!(says("k.txt", &format!("{public}{private}")));
        assert!(
            says("k.pem", &format!("{public}{r}\n")),
            "more than a public key"
        );
        use base64::Engine;
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        assert!(says(
            "kube.txt",
            &format!("client-key-data: {}", b64(&private))
        ));
        assert!(!says(
            "kube.txt",
            &format!("authority: {}", b64(&block("CERTIFICATE")))
        ));
        assert!(says("a.yml", &format!("api_key: |\n\n  {r}\nb: 1\n")));
        assert!(!says("a.yml", "secret: |\nb: 1\n"));
        for t in [
            format!("{}{r}", "whsec_"),
            format!("{}{r}{r}", "ptk_"),
            format!(
                "https://hooks.slack.com/{}/T0A1B2C3D/B0A1B2C3D/{r}",
                "services"
            ),
        ] {
            assert!(says("a.log", &t));
        }
    }

    #[test]
    fn a_character_cut_at_the_heads_end_is_no_raw_key() {
        let body = format!("a{}", "\u{e9} and some words ".repeat(600));
        for pad in 0..32 {
            let b = format!("{}{body}", " ".repeat(pad));
            assert!(!lone_key(Path::new("a"), &b.as_bytes()[..HEAD], 32));
            assert!(!raw_key(&b.as_bytes()[..HEAD], b.len() as u64), "{pad}");
        }
    }

    #[test]
    fn a_long_run_without_a_line_end_is_not_held_whole() {
        // A newline and a key, then nothing but one line: found long before its end.
        struct Counted<'a>(&'a [u8], usize);
        impl Read for Counted<'_> {
            fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
                let n = self.0.read(b)?;
                self.1 += n;
                Ok(n)
            }
        }
        let key = format!(" {}{} ", "ghp_", "A1b2C3d4E5".repeat(3));
        let mut b = vec![b'x'; 32 << 20];
        b[0] = b'\n';
        b[PIECE + 100..PIECE + 100 + key.len()].copy_from_slice(key.as_bytes());
        let mut r = Counted(&b, 0);
        assert!(credentials(&mut r, Some(Shape::Plain), &mut |_| true).unwrap());
        assert!(r.1 <= LINE_MAX + 2 * PIECE, "{}", r.1);
        // One over a cut is still found.
        let mut b = vec![b'x'; 9 << 20];
        b[0] = b'\n';
        let key = format!(" {}{}", "ghp_", "A1b2C3d4E5".repeat(3));
        for at in [LINE_MAX - 9, LINE_MAX, PIECE - 5] {
            let mut b = b.clone();
            b[at..at + key.len()].copy_from_slice(key.as_bytes());
            assert!(credentials(&mut &b[..], Some(Shape::Plain), &mut |_| true).unwrap());
        }
    }

    #[test]
    fn a_reference_hides_no_literal_beside_or_inside_it() {
        let r = &run()[..24];
        for body in [
            format!("PASSWORD=$(echo {r})\n"),
            format!("PASSWORD=`echo {r}`\n"),
            format!("PASSWORD=$(echo {r} | base64 -d)\n"),
            format!("PASSWORD=\"$(printf '%s' {r})\"\n"),
            format!("PASSWORD=$(base64 -d <<< {r})\n"),
            format!("PASSWORD=$(decode {r})\n"),
            "PASSWORD=$(echo horse)\n".into(),
            "PASSWORD=$(a)hunter2x9$(b)\n".into(),
            "PASSWORD=$X # was hunter2x9\n".into(),
            "PASSWORD=$X;hunter2\n".into(),
            "PASSWORD=\"$X;hunter2\"\n".into(),
            "pass=\"$1\"; DB_PASSWORD=hunter2\n".into(),
            "pass=\"$1\"; shift; DB_PASSWORD=hunter2\n".into(),
            "pass=\"$1\" && export DB_PASSWORD=hunter2\n".into(),
            "pass=\"$1\" || pass=hunter2\n".into(),
            "PASSWORD := hunter2\n".into(),
            "PASSWORD ?= hunter2\n".into(),
        ] {
            assert!(says("a.sh", &body), "{body}");
        }
        for body in [
            "password: !!str hunter2x9\n",
            "password: !vault hunter2x9\n",
            "password: blue-key-horse-staple\n",
            "password: blue-horse-key\n",
            "password: postgres1 # dev only\n",
        ] {
            assert!(says("a.yml", body), "{body}");
        }
        for (rel, body) in [
            ("a.sh", "TOKEN=${TOKEN:-$(gh auth token)}\n"),
            ("a.sh", "PASS=$(echo \"$1\" | base64 -d)\n"),
            ("a.sh", "PASS=$(printf '%s\\n' \"$1\")\n"),
            ("a.sh", "  --pass) PASS=\"$2\"; shift 2 ;;\n"),
            ("a.sh", "PASS=$(sha256sum f | cut -d' ' -f1)\n"),
            (
                "Makefile",
                "PASSWORD := $(shell op read x)\nTOKEN ?= $(GH_TOKEN)\n",
            ),
            (
                "a.yml",
                "password: postgres # dev only\nsecret: db-credentials\n",
            ),
            (
                "a.yml",
                "password: !!null\nother_password: $(DB_PASSWORD1)\n",
            ),
        ] {
            assert!(!says(rel, body), "{rel}: {body}");
        }
    }

    #[test]
    fn public_certificates_do_not_count() {
        let r = run();
        let block = |label: &str| format!("-----BEGIN {label}-----\n{r}\n-----END {label}-----\n");
        let cert = block("CERTIFICATE");
        for rel in ["ca.pem", "server.key.txt", "a.yml"] {
            assert!(!says(rel, &format!("{cert}{cert}")), "{rel}");
        }
        let key = block(&["PRIVATE", "KEY"].join(" "));
        assert!(says("ca.pem", &format!("{cert}{key}")));
    }

    #[test]
    fn an_edit_to_a_key_like_file_read_by_its_kind_goes_by_its_values() {
        let adds = |rel: &str, base: &str, now: &str| {
            edit_adds_secret(
                &Body::bytes(now.as_bytes()),
                Path::new(rel),
                base.as_bytes(),
            )
        };
        for (rel, base, now) in [
            (
                "locales/zh/auth.json",
                "{\"login\": \"a\"}",
                "{\"login\": \"b c\"}",
            ),
            ("config/auth.yml", "ttl: 1\n", "ttl: 2\nmode: strict\n"),
            (
                "tokens.json",
                "{\"color\": \"#fff\"}",
                "{\"color\": \"#eee\"}",
            ),
            ("auth.toml", "ttl = 1\n", "ttl = 2\n"),
            ("auth.xml", "<a>1</a>", "<a>2</a>"),
            (
                "src/token.test.snap",
                "exports[`a`] = 1;\n",
                "exports[`a`] = 2;\n",
            ),
        ] {
            assert!(!adds(rel, base, now), "{rel}");
        }
        for (rel, base, now) in [
            ("config/auth.yml", "ttl: 1\n", "ttl: 1\npassword: hunter2\n"),
            ("tokens.json", "{}", "{\"password\": \"hunter2\"}"),
            ("db_password.txt", "one\n", "two\n"),
            ("db_password", "one\n", "two\n"),
            ("app.keystore", "one\n", "two\n"),
        ] {
            assert!(adds(rel, base, now), "{rel}");
        }
    }
}
