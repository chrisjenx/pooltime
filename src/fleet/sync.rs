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

/// Environment names a delivered secret may never take: they change what programs run or load
/// (`PATH`, `NODE_OPTIONS`, `DYLD_*`, `LD_*`…), where Claude Code keeps its files, or which
/// endpoint and key it uses.
const DENIED_SECRET_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "SHELL",
    "USER",
    "TMPDIR",
    "ENV",
    "BASH_ENV",
    "ZDOTDIR",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "PERL5OPT",
    "PERL5LIB",
    "RUBYOPT",
    "RUBYLIB",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
    "GIT_CONFIG_GLOBAL",
    "SSH_AUTH_SOCK",
    "EDITOR",
    "VISUAL",
    "PAGER",
];
const DENIED_SECRET_PREFIXES: &[&str] = &["DYLD_", "LD_", "ANTHROPIC_", "CLAUDE_", "POOLTIME_"];

/// Whether `name` can be a secret: an environment variable name (`[A-Z_][A-Z0-9_]*`, at most 128
/// bytes) that isn't [`reserved_secret`] or one that changes what programs run.
pub fn valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && !reserved_secret(name)
        && !DENIED_SECRET_NAMES.contains(&name)
        && !DENIED_SECRET_PREFIXES.iter().any(|p| name.starts_with(p))
}

// --- Credential detection --------------------------------------------------------------------
//
// Config sync is deny-by-default about credentials: values that look like one stay on their
// machine. These checks never return or log the value they found, only what kind it looked like.

/// An environment variable name that usually holds a credential.
pub fn secret_env_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    [
        "TOKEN",
        "KEY",
        "SECRET",
        "PASSWORD",
        "PASS",
        "AUTH",
        "CREDENTIAL",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// `s` with every `${…}` reference taken out.
pub fn without_refs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        match rest[at..].find('}') {
            Some(end) => rest = &rest[at + end + 1..],
            None => {
                out.push_str(&rest[at..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// A value made only of `${VAR}` references: no literal part that could be a credential.
pub fn pure_ref(s: &str) -> bool {
    s.contains("${") && without_refs(s).trim().is_empty()
}

/// A header value made only of `${VAR}` references, after an optional auth scheme word
/// (`Bearer ${TOKEN}`). `Bearer sk-… ${X}` is not: its literal part may be the credential.
pub fn header_ref(s: &str) -> bool {
    if !s.contains("${") {
        return false;
    }
    let rest = without_refs(s);
    let rest = rest.trim();
    rest.is_empty()
        || ["bearer", "basic", "token"]
            .iter()
            .any(|w| rest.eq_ignore_ascii_case(w))
}

/// Whether an environment entry (`name` = `v`) holds a credential written out: a credential name
/// whose value isn't made only of `${VAR}` references.
pub fn literal_secret_env(name: &str, v: &serde_json::Value) -> bool {
    secret_env_name(name) && !v.as_str().is_some_and(pure_ref)
}

/// Take literal credentials out of a settings value's `env` ([`literal_secret_env`]).
pub fn strip_secret_env(v: &mut serde_json::Value) {
    if let Some(env) = v.get_mut("env").and_then(serde_json::Value::as_object_mut) {
        let before = env.len();
        env.retain(|k, x| !literal_secret_env(k, x));
        if env.is_empty() && before > 0 {
            if let Some(o) = v.as_object_mut() {
                o.shift_remove("env");
            }
        }
    }
}

/// A shared settings value as this machine keeps it: literal credentials that came in dropped,
/// and this machine's own (from `current`) put back.
pub fn restore_secret_env(v: &mut serde_json::Value, current: Option<&serde_json::Value>) {
    strip_secret_env(v);
    let Some(cur) = current
        .and_then(|c| c.get("env"))
        .and_then(serde_json::Value::as_object)
    else {
        return;
    };
    let Some(top) = v.as_object_mut() else {
        return;
    };
    for (k, x) in cur.iter().filter(|(k, x)| literal_secret_env(k, x)) {
        let env = top
            .entry("env".to_owned())
            .or_insert_with(|| serde_json::Value::Object(Default::default()));
        if let Some(env) = env.as_object_mut() {
            env.insert(k.clone(), x.clone());
        }
    }
}

/// Well-known credential prefixes, with how many token characters must follow.
const TOKEN_PREFIXES: &[(&str, usize)] = &[
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("github_pat_", 20),
    ("glpat-", 16),
    ("glsa_", 16),
    ("sk-", 16),
    ("sk_live_", 12),
    ("sk_test_", 12),
    ("rk_live_", 12),
    ("pk_live_", 12),
    ("xoxa-", 10),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("xapp-", 10),
    ("AKIA", 16),
    ("ASIA", 16),
    ("AIza", 30),
    ("npm_", 30),
    ("hf_", 30),
    ("ctx7sk", 16),
    ("shpat_", 20),
    ("dop_v1_", 30),
    ("pypi-", 30),
    ("lin_api_", 20),
    ("sntrys_", 30),
    ("xai-", 20),
];

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Whether `text` has a well-known credential prefix at a word start, followed by enough token
/// characters.
pub fn has_prefixed_token(text: &str) -> bool {
    TOKEN_PREFIXES.iter().any(|(prefix, min)| {
        text.match_indices(prefix).any(|(at, _)| {
            let starts_word = text[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !token_char(c));
            starts_word
                && text[at + prefix.len()..]
                    .chars()
                    .take_while(|c| token_char(*c))
                    .count()
                    >= *min
        })
    })
}

/// Shannon entropy of `s` in bits per character.
fn entropy(s: &str) -> f64 {
    let mut counts = std::collections::HashMap::new();
    let mut n = 0usize;
    for c in s.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
        n += 1;
    }
    if n == 0 {
        return 0.0;
    }
    counts
        .values()
        .map(|&k| {
            let p = k as f64 / n as f64;
            -p * p.log2()
        })
        .sum()
}

/// A run of token characters that looks random enough to be a key: at least `min_len` long, with
/// letters and digits, and high entropy.
fn random_run(s: &str, min_len: usize) -> bool {
    s.len() >= min_len
        && s.chars().any(|c| c.is_ascii_digit())
        && s.chars().any(|c| c.is_ascii_alphabetic())
        && entropy(s) >= 3.5
}

/// The password of a URL's user info (`scheme://user:PASS@host`, or `user:PASS@host`) when it is
/// written out (not a `${VAR}` reference).
pub fn url_password(word: &str) -> bool {
    let rest = word.split_once("://").map_or(word, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let Some((userinfo, _)) = authority.rsplit_once('@') else {
        return false;
    };
    match userinfo.split_once(':') {
        Some((_, pass)) => !pass.is_empty() && !pure_ref(pass),
        None => false,
    }
}

/// An environment-style name (`[A-Z_][A-Z0-9_]*`, two characters at least).
fn env_style(name: &str) -> bool {
    name.len() >= 2
        && name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// A flag or parameter name that usually carries a credential.
pub fn secretish(name: &str) -> bool {
    let n = name.trim_start_matches('-').to_ascii_lowercase();
    [
        "key",
        "token",
        "secret",
        "password",
        "passwd",
        "pwd",
        "pass",
        "auth",
        "credential",
        "bearer",
        "cookie",
        "session",
    ]
    .iter()
    .any(|w| n.contains(w))
}

/// Whether one word of an MCP server's command line or URL (strict: such an entry stays local
/// whole) looks like it holds a credential: a well-known token prefix, a password in a URL, a
/// `NAME=value` assignment of a literal value, or a long random-looking run (in a URL, a
/// token-looking path segment). `${VAR}` parts are taken out first: what's left is literal.
pub fn word_has_secret(word: &str) -> bool {
    let w = without_refs(word);
    if has_prefixed_token(&w) || url_password(word) {
        return true;
    }
    if let Some((name, val)) = word.split_once('=') {
        let name = name.trim_start_matches('-');
        let literal = !val.is_empty() && !pure_ref(val);
        if literal && (env_style(name) || secretish(name)) {
            return true;
        }
    }
    if let Some((_, rest)) = word.split_once("://") {
        let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
        let path = path.split('#').next().unwrap_or("");
        // Past the host: a token-looking path segment (`/mcp/s/<key>/sse`).
        if path.split('/').skip(1).any(|seg| {
            let seg = without_refs(seg);
            seg.len() >= 20
                && seg.chars().any(|c| c.is_ascii_digit())
                && seg.chars().any(|c| c.is_ascii_alphabetic())
        }) {
            return true;
        }
        let query = query.split('#').next().unwrap_or("");
        for kv in query.split('&') {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            if !v.is_empty() && !pure_ref(v) && (secretish(k) || random_run(&without_refs(v), 20)) {
                return true;
            }
        }
    }
    w.split(|c: char| !(token_char(c) || c == '+'))
        .any(|run| random_run(run, 24))
}

/// What kind of credential a bundle file's text seems to hold, if any (never the value): checked
/// before every push, so a file that holds one is refused and reported by path only.
pub fn text_has_secret(text: &str) -> Option<&'static str> {
    if has_prefixed_token(text) {
        return Some("an API token");
    }
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        return Some("a private key");
    }
    let lower = text.to_ascii_lowercase();
    for (at, _) in lower.match_indices("bearer ") {
        let after = &text[at + 7..];
        let value: String = after
            .trim_start()
            .chars()
            .take_while(|c| token_char(*c) || matches!(c, '.' | '+' | '/' | '=' | '$' | '{' | '}'))
            .collect();
        if value.len() >= 16 && !pure_ref(&value) && random_run(&without_refs(&value), 16) {
            return Some("a Bearer token");
        }
    }
    for word in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | ',' | ';' | '<' | '>')
    }) {
        if word.contains("://") && url_password(word) {
            return Some("a password in a URL");
        }
        if let Some((name, val)) = word.split_once('=') {
            let name = name.trim_start_matches(['-', '$']);
            let val =
                val.trim_matches(|c: char| !token_char(c) && c != '$' && c != '{' && c != '}');
            if env_style(name)
                && secret_env_name(name)
                && val.len() >= 12
                && !pure_ref(val)
                && !val.starts_with('$')
                && val.chars().any(|c| c.is_ascii_digit())
                && val.chars().any(|c| c.is_ascii_alphabetic())
            {
                return Some("a credential assignment");
            }
        }
    }
    None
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

    #[test]
    fn secret_names_that_change_what_runs_are_refused() {
        for bad in [
            "PATH",
            "HOME",
            "NODE_OPTIONS",
            "BASH_ENV",
            "DYLD_INSERT_LIBRARIES",
            "LD_PRELOAD",
            "ANTHROPIC_MODEL",
            "CLAUDE_CONFIG_DIR",
        ] {
            assert!(!valid_secret_name(bad), "{bad}");
        }
        assert!(valid_secret_name("GITHUB_TOKEN"));
    }

    #[test]
    fn references_are_told_from_literal_values() {
        assert!(pure_ref("${A}"));
        assert!(pure_ref("${A}${B}"));
        assert!(!pure_ref("x${A}"));
        assert!(!pure_ref("plain"));
        assert!(header_ref("Bearer ${T}"));
        assert!(!header_ref("Bearer sk-abc ${T}"));
        assert!(!header_ref("Bearer abc"));
        assert!(literal_secret_env("GH_TOKEN", &serde_json::json!("v")));
        assert!(!literal_secret_env(
            "GH_TOKEN",
            &serde_json::json!("${GH_TOKEN}")
        ));
        assert!(!literal_secret_env(
            "LOG_LEVEL",
            &serde_json::json!("debug")
        ));
        let mut v = serde_json::json!({"env": {"GH_TOKEN": "mine", "X": "1"}});
        strip_secret_env(&mut v);
        assert_eq!(v, serde_json::json!({"env": {"X": "1"}}));
        let cur = serde_json::json!({"env": {"GH_TOKEN": "mine"}});
        let mut incoming = serde_json::json!({"env": {"DB_PASSWORD": "theirs"}});
        restore_secret_env(&mut incoming, Some(&cur));
        assert_eq!(incoming, serde_json::json!({"env": {"GH_TOKEN": "mine"}}));
    }

    #[test]
    fn token_patterns_are_found_without_flagging_ordinary_text() {
        let fake = |p: &str| format!("{p}{}", "A1b2C3d4E5".repeat(4));
        for text in [
            format!("token: {}", fake("ghp_")),
            format!("x {}", fake("sk-ant-")),
            format!("\"{}\"", fake("xoxb-")),
            "-----BEGIN RSA PRIVATE KEY-----\nx".to_owned(),
            "Authorization: Bearer Zq8Rt2Lm9Xw3Vb7Nk1Ps".to_owned(),
            "url https://u:hunter2@h/x".to_owned(),
            "export API_TOKEN=a1b2c3d4e5f6g7h8".to_owned(),
        ] {
            assert!(text_has_secret(&text).is_some(), "{text}");
        }
        for text in [
            "Use ${GITHUB_TOKEN} from the environment.",
            "commit 4f2a9c1e8b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39",
            "ssh git@github.com:acme/app.git",
            "Bearer ${TOKEN}",
            "a task-runner and a disk-usage tool",
            "\"integrity\": \"sha512-q8Zr2Lk9Xw3Vb7Nm1Pt5Yc6Hd4q8Zr2Lk9Xw3Vb7Nm1Pt5Yc6Hd4==\"",
            "API_TOKEN=${API_TOKEN}",
        ] {
            assert_eq!(text_has_secret(text), None, "{text}");
        }
    }
}
