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
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "JAVA_TOOL_OPTIONS",
    "_JAVA_OPTIONS",
    "XDG_CONFIG_HOME",
    "PROMPT_COMMAND",
];
const DENIED_SECRET_PREFIXES: &[&str] = &[
    "DYLD_",
    "LD_",
    "ANTHROPIC_",
    "CLAUDE_",
    "POOLTIME_",
    "GIT_CONFIG_",
    "NPM_CONFIG_",
];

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

/// A name split into lower-cased words: on anything but letters and digits, and where a lower
/// case letter meets an upper case one (`apiKey`, `X-API-Key`, `GH_PAT`).
fn name_parts(name: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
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

/// A key, flag, header or query parameter name that usually carries a credential (`password`,
/// `apiKey`, `X-API-Key`, `GH_PAT`, `client_secret`), but not one that names something about
/// it (`token_count`, `session_id`, `password_file`).
pub fn secret_key_name(name: &str) -> bool {
    const ONE: &[&str] = &[
        "token",
        "secret",
        "secrets",
        "password",
        "passwd",
        "passphrase",
        "pwd",
        "pw",
        "pass",
        "auth",
        "authorization",
        "credential",
        "credentials",
        "cookie",
        "session",
        "pat",
        "dsn",
        "apikey",
        "privatekey",
        "webhook",
        "bearer",
    ];
    const TWO: &[(&str, &str)] = &[
        ("api", "key"),
        ("access", "key"),
        ("secret", "key"),
        ("private", "key"),
        ("client", "secret"),
        ("account", "key"),
        ("app", "key"),
        ("master", "key"),
        ("signing", "key"),
        ("encryption", "key"),
    ];
    const ABOUT: &[&str] = &[
        "id", "ids", "name", "names", "count", "file", "path", "dir", "url", "uri", "type",
        "length", "limit", "timeout", "ttl", "expiry", "expires", "at", "ms", "env", "var",
        "helper", "endpoint", "host", "header", "tokens",
    ];
    let parts = name_parts(name);
    if parts.last().is_some_and(|p| ABOUT.contains(&p.as_str())) {
        return false;
    }
    parts.iter().any(|p| ONE.contains(&p.as_str()))
        || parts
            .windows(2)
            .any(|w| TWO.contains(&(w[0].as_str(), w[1].as_str())))
}

/// Claude Code settings named like a credential that aren't one (`MAX_THINKING_TOKENS`).
fn config_env_name(name: &str) -> bool {
    name.starts_with("MAX_") || name.ends_with("_TOKENS")
}

/// An environment variable name that usually holds a credential.
pub fn secret_env_name(name: &str) -> bool {
    if config_env_name(name) {
        return false;
    }
    let n = name.to_ascii_uppercase();
    let parts = name_parts(name);
    secret_key_name(name)
        || [
            "TOKEN",
            "KEY",
            "SECRET",
            "PASSWORD",
            "PASS",
            "CREDENTIAL",
            "COOKIE",
            "SESSION",
            "DSN",
            "WEBHOOK",
            "PRIVATE",
        ]
        .iter()
        .any(|w| n.contains(w))
        || parts.iter().any(|p| {
            p == "pat" || p.ends_with("auth") || (p.starts_with("auth") && !p.starts_with("author"))
        })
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

/// Whether an environment entry (`name` = `v`) holds a credential written out: a value not made
/// only of `${VAR}` references, under a credential name or itself looking like one (a password
/// in a URL, a token in a query, a well-known prefix, a long random run).
pub fn literal_secret_env(name: &str, v: &serde_json::Value) -> bool {
    match v.as_str() {
        Some(s) if pure_ref(s) => false,
        Some(s) => secret_env_name(name) || s.split_whitespace().any(word_has_secret),
        None => secret_env_name(name),
    }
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

/// How an incoming Slack webhook's URL goes on past the scheme.
const SLACK_HOOK: &str = "hooks.slack.com/services/T";
/// Prefixes documentation shows with a made-up rest ([`candidate`]).
const SAMPLED: &[&str] = &["whsec_", "ptk_", "ptf_", "ptc_", SLACK_HOOK];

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
    ("rk_test_", 12),
    ("pk_live_", 12),
    ("xoxa-", 10),
    ("xoxb-", 10),
    ("xoxe-", 10),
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
    ("whsec_", 20),
    ("ptk_", 40),
    ("ptf_", 40),
    ("ptc_", 40),
    // An incoming webhook's URL is its credential: the team's id starts what follows.
    (SLACK_HOOK, 8),
];

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Whether `text` has a well-known credential prefix at a word start, followed by enough token
/// characters.
pub fn has_prefixed_token(text: &str) -> bool {
    prefixed_tokens(text).next().is_some()
}

/// The tokens [`has_prefixed_token`] looks for, whole.
fn prefixed_tokens(text: &str) -> impl Iterator<Item = &str> {
    TOKEN_PREFIXES.iter().flat_map(move |(prefix, min)| {
        text.match_indices(prefix).filter_map(move |(at, _)| {
            let starts_word = text[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !token_char(c));
            if !starts_word {
                return None;
            }
            // Token characters are ASCII: a count of them is a length.
            let rest = &text.as_bytes()[at + prefix.len()..];
            let run = rest
                .iter()
                .take_while(|b| token_char(char::from(**b)))
                .count();
            // All zeros is a made-up one (`T00000000`, in Slack's own docs).
            let real = run >= *min && rest[..run].iter().any(|b| *b != b'0');
            // A webhook's secret is in the parts after the team's.
            let all = match *prefix == SLACK_HOOK {
                true => rest
                    .iter()
                    .take_while(|b| **b == b'/' || token_char(char::from(**b)))
                    .count(),
                false => run,
            };
            let from = at + prefix.len();
            let sample = SAMPLED.contains(prefix) && candidate(&text[from..from + all]).is_none();
            (real && !sample).then(|| &text[at..from + all])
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
        // Past the host: a token-looking path segment (`/mcp/s/<key>/sse`): letters and
        // digits, or a long run of letters alone (a random key can be all letters).
        if path.split('/').skip(1).any(|seg| {
            let seg = without_refs(seg);
            (seg.len() >= 20
                && seg.chars().any(|c| c.is_ascii_digit())
                && seg.chars().any(|c| c.is_ascii_alphabetic()))
                || (seg.len() >= 24 && seg.chars().all(|c| c.is_ascii_alphabetic()))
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

/// `v` without surrounding quotes and punctuation, unless it is clearly not a credential: too
/// short, a reference, a number or a placeholder.
pub fn candidate(v: &str) -> Option<&str> {
    let v = v.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | ',' | ';' | '(' | ')'));
    if v.len() < 6 || pure_ref(v) || v.starts_with(['$', '<', '{', '%', '[']) {
        return None;
    }
    if v.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let l = v.to_ascii_lowercase();
    let placeholder = [
        "xxx",
        "...",
        "\u{2026}",
        "your",
        "example",
        "changeme",
        "redacted",
        "placeholder",
        "<",
        "_here",
    ]
    .iter()
    .any(|p| l.contains(p));
    (!placeholder).then_some(v)
}

/// A value that looks random enough to be a credential on its own: a well-known token prefix,
/// a JWT, a high-entropy run, or 16+ characters mixing upper and lower case and digits. Used
/// where the surrounding text is prose or a command line (`password: …`, `-p …`, `Bearer …`).
fn strong_value(v: &str) -> bool {
    let Some(v) = candidate(v) else {
        return false;
    };
    let upper = v.chars().any(|c| c.is_ascii_uppercase());
    let lower = v.chars().any(|c| c.is_ascii_lowercase());
    let digit = v.chars().any(|c| c.is_ascii_digit());
    has_prefixed_token(v)
        || jwt(v)
        || random_run(v, 16)
        || (v.len() >= 16 && upper && lower && digit)
}

/// Whether `label` is one word that a text lists secrets' names after (`secrets: …`): not a
/// password's, which people make of words, nor a setting's (`jwt_secret`), which has a value.
fn secret_word(label: &str) -> bool {
    [
        "secret",
        "secrets",
        "token",
        "tokens",
        "credential",
        "credentials",
    ]
    .iter()
    .any(|w| label.eq_ignore_ascii_case(w))
}

/// Where the text that may hold the value of what is named at byte `from` ends, and where that
/// line does: with the next line that isn't blank, and up to three indented ones behind it (a
/// YAML entry's `value:` further down).
fn value_near(text: &str, from: usize) -> (usize, usize) {
    let eol = |at: usize| text[at..].find('\n').map_or(text.len(), |n| at + n);
    let line = eol(from);
    let blank = text[line..].len() - text[line..].trim_start().len();
    let mut end = eol(line + blank);
    for _ in 0..3 {
        if !text[end..]
            .trim_start_matches('\n')
            .starts_with([' ', '\t'])
        {
            break;
        }
        end = eol(end + 1);
    }
    (line, end)
}

/// Whether `v` is the name of a variable or CI secret (`APP_PROD_SERVICE_ACCOUNT_B64`), not a
/// value: three or more parts in capitals, one of them a word such names are made of, and fewer
/// than half of them ending in a digit or two (`B64`, `V2`). Strict, since what it takes for a
/// name isn't looked at as a credential: a random value has digits all over. A passphrase can
/// look like this, so it only counts after a [`secret_word`].
fn names_a_secret(v: &str) -> bool {
    const WORDS: &[&str] = &[
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PAT",
        "ACCOUNT",
        "CREDENTIAL",
        "CREDENTIALS",
        "CERT",
        "CERTIFICATE",
        "KEYSTORE",
        "WEBHOOK",
        "ID",
        "URL",
        "DSN",
    ];
    let parts: Vec<&str> = v.split('_').collect();
    let plain = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_uppercase());
    let numbered = |p: &str| {
        let word = p.trim_end_matches(|c: char| c.is_ascii_digit());
        plain(word) && word.len() <= 5 && p.len() - word.len() <= 2
    };
    let words = parts.iter().filter(|p| plain(p)).count();
    parts.len() >= 3
        && words * 2 > parts.len()
        && parts
            .iter()
            .all(|p| p.len() <= 14 && (plain(p) || numbered(p)))
        && parts.iter().any(|p| WORDS.contains(p))
}

/// A value in an assignment (`NAME=value`, a JSON string, a query parameter, a long flag's
/// argument): 8+ characters with letters and digits and no word breaks, or [`strong_value`].
pub fn assigned_value(v: &str) -> bool {
    if strong_value(v) {
        return true;
    }
    let Some(v) = candidate(v) else {
        return false;
    };
    v.len() >= 8
        && v.chars().any(|c| c.is_ascii_digit())
        && v.chars().any(|c| c.is_ascii_alphabetic())
        && !v.contains(['-', ' ', ':', '/', '.'])
}

/// A password in a URL in prose: written out, and not a placeholder (`u:p@h`, `user:pass@h`).
fn text_url_password(word: &str) -> bool {
    if !url_password(word) {
        return false;
    }
    let rest = word.split_once("://").map_or(word, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let pass = authority
        .rsplit_once('@')
        .and_then(|(u, _)| u.split_once(':'))
        .map_or("", |(_, p)| p);
    pass.len() >= 4
        && !["pass", "password", "passwd", "secret", "token", "changeme"]
            .contains(&pass.to_ascii_lowercase().as_str())
        && candidate(&format!("{pass}xx")).is_some()
}

/// A JSON Web Token: three base64url parts, the first a JSON header (`eyJ…`).
fn jwt(word: &str) -> bool {
    let parts: Vec<&str> = word.split('.').collect();
    parts.len() == 3
        && parts[0].starts_with("eyJ")
        && parts
            .iter()
            .all(|p| p.len() >= 8 && p.chars().all(|c| token_char(c) || c == '='))
}

/// Auth schemes a credential follows (`Authorization: Basic …`).
const SCHEMES: &[&str] = &["bearer", "basic", "token", "digest"];

/// Short flags that may take a credential (`-p PASS`, `-k KEY`, `-t TOKEN`): only with a value
/// that looks random on its own, since they mean other things too (`cargo test -p crate`).
const SHORT_SECRET_FLAGS: &[&str] = &["-p", "-P", "-k", "-K", "-t", "-T", "-a"];

/// A long flag that takes a credential (`--token`, `--api-key`, `--password`); `--session` and
/// `--auth-…` name modes more often than secrets.
fn secret_flag_name(flag: &str) -> bool {
    let parts = name_parts(flag);
    secret_key_name(flag) && !parts.iter().any(|p| p == "auth" || p == "session")
}

/// `"key": "value"` pairs in JSON text.
pub fn json_pairs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.match_indices('"').filter_map(move |(at, _)| {
        // `at` closes a key when `:` and an opening quote follow.
        let rest = text[at + 1..].trim_start();
        let rest = rest.strip_prefix(':')?.trim_start().strip_prefix('"')?;
        let value = &rest[..rest.find('"')?];
        let key_start = text[..at].rfind('"')?;
        Some((&text[key_start + 1..at], value))
    })
}

/// What kind of credential a bundle file's text seems to hold, if any (never the value): checked
/// before every push, so a file that holds one is refused and reported by path only. Looks for
/// well-known token prefixes, private key blocks, JWTs, passwords and tokens in URLs, and a
/// credential next to a credential-sounding name (`"apiKey": "…"`, `GH_PAT=…`, `Password=…;`,
/// `password: …`, `X-API-Key: …`), flag (`--token …`, `-p …`, `-u user:pass`) or auth scheme
/// (`Bearer …`, `Basic …`). In prose and command lines the value must look random on its own, so
/// ordinary docs (`cargo test -p crate`, `secret: stored-in-keychain`,
/// `CI secrets: APP_SIGNING_KEY_B64`) and git SHAs pass.
pub fn text_has_secret(text: &str) -> Option<&'static str> {
    if let Some(kind) = each_secret(text, &mut |_| true) {
        return Some(kind);
    }
    (text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----")).then_some("a private key")
}

/// A credential [`each_secret`] found: the name beside it (empty for one known by its own shape)
/// and its text. Never shown or logged.
pub struct FoundSecret<'a> {
    pub name: &'a str,
    pub value: &'a str,
}

/// Every credential in `text` [`text_has_secret`] looks for but private key blocks, handed to
/// `take` until it says that one counts: that one's kind. A session move uses it too
/// (`agent/moves/secrets.rs`), to tell what an edit adds from what was there.
pub fn each_secret(
    text: &str,
    take: &mut dyn FnMut(FoundSecret<'_>) -> bool,
) -> Option<&'static str> {
    let mut found = |name: &str, value: &str| take(FoundSecret { name, value });
    for t in prefixed_tokens(text) {
        if found("", t) {
            return Some("an API token");
        }
    }
    for (k, v) in json_pairs(text) {
        if secret_key_name(k) && assigned_value(v) && found(k, v) {
            return Some("a credential value");
        }
    }
    let words: Vec<&str> = text
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '"' | '\'' | '`' | '(' | ')' | ',' | ';' | '<' | '>' | '{' | '}' | '[' | ']'
                )
        })
        .filter(|w| !w.is_empty())
        .collect();
    let at = |i: usize| words.get(i).copied().unwrap_or("");
    // The value after a name: past a lone `=` or `:`, and past an auth scheme word.
    let value_after = |mut i: usize| -> &str {
        if matches!(at(i), "=" | ":") {
            i += 1;
        }
        if SCHEMES.iter().any(|s| at(i).eq_ignore_ascii_case(s)) {
            i += 1;
        }
        at(i)
    };
    let offset = |w: &str| w.as_ptr() as usize - text.as_ptr() as usize;
    // The words before this one were looked at behind a secret's name: never twice.
    let mut looked = 0;
    let mut near = (0, 0);
    for (i, w) in words.iter().copied().enumerate() {
        if w.contains("://") && text_url_password(w) && found("", w) {
            return Some("a password in a URL");
        }
        if let Some((_, query)) = w.split_once('?') {
            for kv in query.split(['&', '#']) {
                if let Some((k, v)) = kv.split_once('=') {
                    if secret_key_name(k) && assigned_value(v) && found(k, v) {
                        return Some("a credential in a URL");
                    }
                }
            }
        }
        if jwt(w) && found("", w) {
            return Some("a JWT");
        }
        // name=value (`GH_PAT=…`, `Password=…;`, `--token=…`)
        if let Some((n, v)) = w.split_once('=') {
            let flag = n.starts_with('-');
            let n = n.trim_start_matches(['-', '$']);
            let named = if flag {
                secret_flag_name(n)
            } else {
                secret_key_name(n) || (env_style(n) && secret_env_name(n))
            };
            if !n.is_empty() && named {
                let (v, ok) = if v.is_empty() {
                    let v = value_after(i + 1);
                    (v, strong_value(v))
                } else {
                    (v, assigned_value(v))
                };
                if ok && found(n, v) {
                    return Some("a credential assignment");
                }
            }
        }
        // name: value (YAML, a header, prose) and `name = value`: random-looking values only.
        let named = w
            .strip_suffix(':')
            .or_else(|| matches!(at(i + 1), ":" | "=").then_some(w));
        if let Some(n) = named.filter(|n| !n.is_empty()) {
            let v = value_after(i + 1);
            let colon = w.ends_with(':') || at(i + 1) == ":";
            if colon && secret_word(n) && strong_value(v) && names_a_secret(v.trim_end_matches('.'))
            {
                // `CI secrets: APP_SIGNING_KEY_B64 - …` names one: the credential, if it is
                // there too, is in the rest of that line or near below.
                let from = offset(v) + v.len();
                if near.1 == 0 || from > near.0 {
                    near = value_near(text, from);
                }
                let mut j = looked.max(i + 1);
                while j < words.len() && offset(words[j]) < near.1 {
                    let v = words[j];
                    j += 1;
                    if offset(v) >= from
                        && strong_value(v)
                        && !names_a_secret(v.trim_end_matches(['.', ':']))
                        && found(n, v)
                    {
                        return Some("a credential value");
                    }
                }
                looked = j;
                continue;
            }
            if secret_key_name(n) && strong_value(v) && found(n, v) {
                return Some("a credential value");
            }
        }
        // A flag that takes a credential.
        if w.starts_with('-') && w.len() > 1 && !w.contains('=') {
            let next = at(i + 1);
            let long = w.starts_with("--")
                && secret_flag_name(w.trim_start_matches('-'))
                && assigned_value(next);
            let short = SHORT_SECRET_FLAGS.contains(&w) && strong_value(next);
            if (long || short) && found(w, next) {
                return Some("a credential after a flag");
            }
            if matches!(w, "-u" | "--user") {
                if let Some((_, pass)) = next.split_once(':') {
                    let plain = pass.chars().all(|c| c.is_ascii_alphabetic() || c == '*');
                    if !pass.is_empty()
                        && !pure_ref(pass)
                        && !pass.chars().all(|c| c.is_ascii_digit())
                        && !plain
                        && found(w, pass)
                    {
                        return Some("a password after a flag");
                    }
                }
            }
        }
        // An auth scheme and its credential (`Bearer<TAB>…`, `Basic …`).
        if SCHEMES[..2].iter().any(|s| w.eq_ignore_ascii_case(s))
            && strong_value(at(i + 1))
            && found("", at(i + 1))
        {
            return Some("a credential after an auth scheme");
        }
    }
    None
}

/// Two copies of the MCP servers file as one: every server either has, sorted by name; for a
/// name both have, the newer write's entry (`incoming_newer`). `None` if either isn't a JSON
/// object.
/// With `base` (the copy the incoming write was made from), a server that was in it and one
/// side no longer has was removed on purpose, and stays removed.
pub fn union_servers(
    current: &[u8],
    incoming: &[u8],
    incoming_newer: bool,
    base: Option<&[u8]>,
) -> Option<Vec<u8>> {
    use serde_json::{Map, Value};
    let cur: Map<String, Value> = serde_json::from_slice(current).ok()?;
    let inc: Map<String, Value> = serde_json::from_slice(incoming).ok()?;
    let base: Map<String, Value> = base
        .and_then(|b| serde_json::from_slice(b).ok())
        .unwrap_or_default();
    let removed: Vec<String> = base
        .keys()
        .filter(|k| !cur.contains_key(*k) || !inc.contains_key(*k))
        .cloned()
        .collect();
    let (older, newer) = if incoming_newer {
        (cur, inc)
    } else {
        (inc, cur)
    };
    let mut all: std::collections::BTreeMap<String, Value> = older.into_iter().collect();
    all.extend(newer);
    for k in removed {
        all.remove(&k);
    }
    let out: Map<String, Value> = all.into_iter().collect();
    let mut text = serde_json::to_string_pretty(&Value::Object(out)).ok()?;
    text.push('\n');
    Some(text.into_bytes())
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
    fn documentation_samples_of_tokens_do_not_count() {
        let slack = |rest: &str| format!("https://hooks.slack.com/{}/{rest}", "services");
        for t in [
            slack("TXXXXXXXX/BXXXXXXXX/XXXXXXXXXXXXXXXXXXXXXXXX"),
            slack("T01AB2CD3/B01AB2CD3/XXXXXXXXXXXXXXXXXXXXXXXX"),
            format!("{}{}", "whsec_", "x".repeat(32)),
            "whsec_your_webhook_signing_secret".into(),
            format!("{}{}", "ptk_", "x".repeat(64)),
        ] {
            assert!(!has_prefixed_token(&t), "{t}");
        }
        let r = "A1b2C3d4E5f6G7h8J9k0L1m2";
        assert!(has_prefixed_token(&slack(&format!(
            "T01AB2CD3/B01AB2CD3/{r}"
        ))));
        assert!(has_prefixed_token(&format!("{}{r}", "whsec_")));
    }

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

    #[test]
    fn the_scanner_finds_credentials_in_the_usual_text_forms() {
        let jwt = format!(
            "{}.{}.{}",
            "eyJhbGciOiJIUzI1NiJ9",
            "eyJzdWIiOiIxMjM0NTY3ODkwIn0",
            "dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U"
        );
        for text in [
            "curl -H 'X-API-Key: Zq8Rt2Lm9Xw3Vb7Nk1Ps' https://h".to_owned(),
            "curl -u admin:pw123 https://h".to_owned(),
            "run --token Zq8Rt2Lm9X".to_owned(),
            "mysql -p Zq8Rt2Lm9Xw3Vb7Nk1Ps".to_owned(),
            "gh --pat Zq8Rt2Lm9X".to_owned(),
            "https://api.example.com/v1?api_key=Zq8Rt2Lm9X".to_owned(),
            "{\"password\": \"hunter2x\"}".to_owned(),
            "token: Zq8Rt2Lm9Xw3Vb7Nk1Ps".to_owned(),
            jwt,
            "aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYzq8Rt2Lm9X1".to_owned(),
            "Authorization: Basic YWRtaW46cHcxMjM=".to_owned(),
            "Authorization: Bearer\tZq8Rt2Lm9Xw3Vb7N".to_owned(),
            "export GH_PAT=Zq8Rt2Lm9X".to_owned(),
            "Server=db;User Id=sa;Password=Hunter2x;".to_owned(),
        ] {
            assert!(text_has_secret(&text).is_some(), "{text}");
        }
        for text in [
            "commit 4f2a9c1e8b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39 and 9b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e3f2a1b0c",
            "mkdir -p src && ssh -p 2222 host",
            "docker build -t app:1.2 .",
            "\"key\": \"ctrl+shift+p\"",
            "token_count: 123456",
            "session_id: 5f3a2b1c",
            "\"MAX_THINKING_TOKENS\": \"31999\"",
            "password: ${DB_PASSWORD}",
            "a basic setup with Bearer tokens explained",
            "author: Someone Else2",
            "cargo test -p pooltime-core",
            "cargo run -p harness",
            "ssh-keygen -t ed25519",
            "pytest -k test_login",
            "git log -p HEAD~3",
            "mvn -P release-profile",
            "run it with --session my-session",
            "login --auth-method oauth2",
            "Auth: OAuth2",
            "auth: required-for-all",
            "secret: stored-in-keychain",
            "the password: Hunter-style rules apply",
            "\"allow\": [\"Bash(cargo test -p foo-bar:*)\"]",
            "docker run -u 1000:1000 img",
            "postgresql://u:p@h/db and https://user:pass@host/x",
        ] {
            assert_eq!(text_has_secret(text), None, "{text}");
        }
    }

    #[test]
    fn a_keys_name_in_prose_is_no_credential_but_a_real_one_there_is() {
        for text in [
            "Put its prod keys in the CI secrets: `APP_FIREBASE_PROD_SERVICE_ACCOUNT_B64`, `APP_PROD_PROJECT_ID`",
            "secret: MY_APP_SIGNING_KEY_V2",
            "It is in the CI secret: APP_PROD_SERVICE_ACCOUNT_B64.",
            "CI secrets: `APP_PROD_SERVICE_ACCOUNT_B64` `APP_TEST_SERVICE_ACCOUNT_B64` and that is all",
        ] {
            assert_eq!(text_has_secret(text), None, "{text}");
        }
        for text in [
            "Put its prod keys in the CI secrets: `Zq8Rt2Lm9Xw3Vb7Nk1Ps`, `APP_PROD_PROJECT_ID`",
            // Behind the name.
            "CI secrets: `APP_PROD_SERVICE_ACCOUNT_B64` Zq8Rt2Lm9Xw3Vb7Nk1Ps",
            "CI secrets: APP_PROD_SERVICE_ACCOUNT_B64: Zq8Rt2Lm9Xw3Vb7Nk1Ps",
            "CI secrets: `APP_PROD_SERVICE_ACCOUNT_B64` = `Zq8Rt2Lm9Xw3Vb7Nk1Ps`",
            "CI secrets: `APP_PROD_SERVICE_ACCOUNT_B64`, `APP_PROD_API_KEY_V2`: Zq8Rt2Lm9Xw3Vb7Nk1Ps",
            "CI secrets: APP_PROD_SERVICE_ACCOUNT_B64=Zq8Rt2Lm9Xw3Vb7Nk1Ps",
            // Capitals, digits and underscores, but no name, or not where one goes.
            "password: MY_SUPER_SECRET_JWT_KEY1",
            "jwt_secret: WINTER_TOKEN_HOUSE_X9",
            "secret: Q7ZK2_M9XW3_VB7NK_1PS4T",
            "token: K7QX2M9FJ4T8W3ZB",
            "secret: KEY_9F3K2_X7Q1Z_88B2C",
            "password: BRIGHT_SUMMER_HOUSE_2024",
            "password: PURPLE_WINTER_HOUSE7",
            // Assigned, it is the value.
            "API_TOKEN=APP_PROD_SERVICE_ACCOUNT_B64",
        ] {
            assert!(text_has_secret(text).is_some(), "{text}");
        }
        for between in [
            " ",
            ", ",
            " - ",
            " -> ",
            " → ",
            " | ",
            "|",
            " / ",
            " # ",
            " == ",
            " := ",
            " => ",
            " is ",
            " set to ",
            " and ",
            " (staging) ",
            " : value ",
            "\n  value: ",
            ". ",
            "`. ",
            "\n",
            "\n\n- ",
            "\n  env: prod\n  value: ",
            ", APP_PROD_PROJECT_ID, APP_PROD_API_KEY_V2 - ",
        ] {
            let text =
                format!("CI secrets: APP_PROD_SERVICE_ACCOUNT_B64{between}Zq8Rt2Lm9Xw3Vb7Nk1Ps");
            assert!(text_has_secret(&text).is_some(), "{text}");
        }
        // Long lists of names take no time to speak of (quadratic: minutes).
        for list in [
            "secret: APP_PROD_SERVICE_ACCOUNT_B64 ",
            "secret : APP_PROD_SERVICE_ACCOUNT_B64 : ",
            "  secret: APP_PROD_SERVICE_ACCOUNT_B64\n",
        ] {
            let list = list.repeat(5_000) + &"\n".repeat(200_000);
            let start = std::time::Instant::now();
            assert_eq!(text_has_secret(&list), None);
            assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
        }
    }

    #[test]
    fn this_repos_own_docs_are_never_refused() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = vec![root.join("AGENTS.md")];
        for e in std::fs::read_dir(root.join("docs")).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "md") {
                files.push(p);
            }
        }
        assert!(files.len() > 10);
        let refused: Vec<String> = files
            .iter()
            .filter(|p| {
                let text = std::fs::read_to_string(p).unwrap_or_default();
                text_has_secret(&text).is_some()
            })
            .map(|p| p.display().to_string())
            .collect();
        assert!(refused.is_empty(), "refused: {refused:?}");
    }

    #[test]
    fn env_names_cover_more_credentials_but_not_claude_settings() {
        for name in [
            "GH_PAT",
            "SESSION_COOKIE",
            "SENTRY_DSN",
            "SLACK_WEBHOOK_URL",
            "PRIVATE_THING",
            "OAUTH",
            "MY_AUTH",
        ] {
            assert!(secret_env_name(name), "{name}");
        }
        for name in [
            "MAX_THINKING_TOKENS",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
            "MAX_MCP_OUTPUT_TOKENS",
            "PATH",
            "GIT_AUTHOR_NAME",
            "LOG_LEVEL",
        ] {
            assert!(!secret_env_name(name), "{name}");
        }
        // A value can give itself away whatever its name.
        assert!(literal_secret_env(
            "DB_URL",
            &serde_json::json!("postgresql://u:p@h/db")
        ));
        assert!(!literal_secret_env(
            "DB_URL",
            &serde_json::json!("postgresql://h/db")
        ));
    }

    #[test]
    fn more_secret_names_that_change_what_runs_are_refused() {
        for bad in [
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "GIT_ASKPASS",
            "SSH_ASKPASS",
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "JAVA_TOOL_OPTIONS",
            "NPM_CONFIG_REGISTRY",
            "XDG_CONFIG_HOME",
            "PROMPT_COMMAND",
        ] {
            assert!(!valid_secret_name(bad), "{bad}");
        }
    }

    #[test]
    fn concurrent_mcp_copies_merge_by_server_name() {
        let cur = br#"{"a":{"command":"a1"},"b":{"command":"b"}}"#;
        let inc = br#"{"a":{"command":"a2"},"c":{"command":"c"}}"#;
        let m: serde_json::Value =
            serde_json::from_slice(&union_servers(cur, inc, true, None).unwrap()).unwrap();
        assert_eq!(m["a"]["command"], "a2");
        assert!(m.get("b").is_some() && m.get("c").is_some());
        let m: serde_json::Value =
            serde_json::from_slice(&union_servers(cur, inc, false, None).unwrap()).unwrap();
        assert_eq!(m["a"]["command"], "a1");
        // From a base that had `b`: the incoming side removed it, so it stays removed; `c`,
        // new there, stays.
        let base = br#"{"a":{"command":"a1"},"b":{"command":"b"}}"#;
        let m: serde_json::Value =
            serde_json::from_slice(&union_servers(cur, inc, true, Some(base)).unwrap()).unwrap();
        assert!(m.get("b").is_none() && m.get("c").is_some());
    }
}
