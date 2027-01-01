//! Masking credentials in free text: what plugins are shown of a session (its messages and tool
//! summaries) and what plugins write to their logs. Best effort and deliberately eager: a masked
//! word that wasn't a secret costs little, a leaked one a lot.
//!
//! Masked: well-known token shapes at a word start (`xoxb-…`, `ghp_…`, `sk-…`, `AKIA…`, …), the
//! value after a credential-like key in any common syntax (`token=…`, `GITHUB_TOKEN: …`,
//! `"api_key": "…"`, `Authorization: Bearer …`), JSON Web Tokens and PEM private key blocks.

/// Prefixes of tokens that are secrets by shape (case-sensitive, at a word start).
const TOKEN_PREFIXES: &[&str] = &[
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxe-",
    "xapp-",
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "glpat-",
    "sk-",
    "sk_live_",
    "rk_live_",
    "AKIA",
    "AIza",
    // pooltime's own: machine and view tokens, a machine's pool key, client keys, join codes.
    "ptf_",
    "ptk_",
    "ptc_",
    "ptj1.",
    "ptj2.",
];

/// Key names whose value is a secret (case-insensitive; also as the last part of a longer name:
/// `GITHUB_TOKEN`, `db-password`).
const KEYS: &[&str] = &[
    "token",
    "password",
    "passwd",
    "pwd",
    "secret",
    "apikey",
    "api_key",
    "api-key",
    "authorization",
    "auth",
    "credential",
    "credentials",
    "private_key",
    "proxy_key",
    "access_key",
    "secret_access_key",
];

/// Words that start a sentence after `credential: …` and are nobody's credential.
const PROSE: &[&str] = &[
    "a", "all", "an", "and", "any", "are", "as", "at", "both", "by", "can", "do", "each", "for",
    "from", "has", "how", "if", "in", "is", "it", "its", "no", "none", "not", "of", "on", "one",
    "only", "or", "see", "that", "the", "their", "there", "these", "they", "this", "those", "to",
    "two", "was", "we", "what", "when", "where", "which", "who", "why", "with", "you", "your",
];

/// Shortest tail after a token prefix that counts as a token.
const MIN_TOKEN: usize = 4;

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '+' | '/' | '=' | ':')
}

/// Byte length of the leading run of `s` whose chars satisfy `f`.
fn run(s: &str, mut f: impl FnMut(char) -> bool) -> usize {
    s.chars().take_while(|c| f(*c)).map(char::len_utf8).sum()
}

/// Whether identifier `id` names a credential.
fn secret_key(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    KEYS.iter().any(|k| {
        id == *k
            || id
                .strip_suffix(k)
                .is_some_and(|head| head.ends_with('_') || head.ends_with('-'))
    })
}

/// `text` with every credential replaced by `mark` (the key or token prefix stays visible).
pub fn redact(text: &str, mark: &str) -> String {
    redact_prefix(text, mark, usize::MAX)
}

/// The start of [`redact`]`(text, mark)`: all of it when that is at most `max` bytes, else a
/// prefix of it longer than `max`, without masking further into `text` than that needs (what is
/// cut off later anyway, as in a long tool result, isn't scanned).
pub fn redact_prefix(text: &str, mark: &str, max: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max.saturating_add(64)));
    let mut i = 0;
    while i < text.len() && out.len() <= max {
        let rest = &text[i..];
        let at_word_start = i == 0 || !word_char(text[..i].chars().next_back().unwrap_or(' '));
        if let Some(n) = pem_block(rest) {
            out.push_str("-----BEGIN PRIVATE KEY-----");
            out.push_str(mark);
            out.push_str("-----END PRIVATE KEY-----");
            i += n;
            continue;
        }
        if at_word_start {
            if let Some((keep, skip)) = token_at(rest).or_else(|| keyed_at(rest)) {
                out.push_str(&rest[..keep]);
                out.push_str(mark);
                i += skip;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    out
}

/// A PEM private key block at the start of `s`: its byte length.
fn pem_block(s: &str) -> Option<usize> {
    if !s.starts_with("-----BEGIN ") {
        return None;
    }
    let header_end = s[11..].find("-----")? + 11;
    if !s[..header_end].contains("PRIVATE KEY") {
        return None;
    }
    let end = s.find("-----END ")?;
    let close = s[end + 9..].find("-----")? + end + 9 + 5;
    Some(close)
}

/// A token at the start of `s`: (bytes to keep, bytes to skip).
fn token_at(s: &str) -> Option<(usize, usize)> {
    // A JSON Web Token: three base64url parts.
    if s.starts_with("eyJ") {
        let n = run(s, |c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
        });
        if n >= 20 && s[..n].matches('.').count() >= 2 {
            return Some((3, n));
        }
    }
    let p = TOKEN_PREFIXES.iter().find(|p| s.starts_with(**p))?;
    let n = run(&s[p.len()..], token_char);
    (n >= MIN_TOKEN).then_some((p.len(), p.len() + n))
}

/// Whether the first `n` bytes of `s` are one of the [`PROSE`] words, whole.
fn prose(s: &str, n: usize) -> bool {
    let word = s[..n].trim_end_matches(['.', ':']);
    let after = s[n..].trim_start_matches([',', ';', ')', '?', '!']);
    PROSE.iter().any(|p| word.eq_ignore_ascii_case(p))
        && (after.is_empty() || after.starts_with(char::is_whitespace))
}

/// The longest name with dots in it that is looked at as one.
const MAX_DOTTED: usize = 256;

/// A credential-like key with its value at the start of `s`: `key=value`, `key: value`,
/// `"key": "value"`, `Bearer value`; (bytes to keep, bytes to skip).
fn keyed_at(s: &str) -> Option<(usize, usize)> {
    // A name after a dot is looked at by itself later, so a long row of them needs no end here: that
    // would take time by the square of its length.
    let (mut at, mut dotted) = (0, false);
    let id_len = run(s, |c| {
        at += 1;
        dotted |= c == '.';
        (word_char(c) || c == '.') && (at <= MAX_DOTTED || !dotted)
    });
    if id_len == 0 {
        return None;
    }
    let id = &s[..id_len];
    let mut j = id_len;
    if id.eq_ignore_ascii_case("bearer") || id.eq_ignore_ascii_case("basic") {
        let ws = run(&s[j..], |c| c == ' ' || c == '\t');
        if ws == 0 {
            return None;
        }
        j += ws;
        let n = run(&s[j..], token_char);
        return (n >= MIN_TOKEN).then_some((j, j + n));
    }
    if !secret_key(id) {
        return None;
    }
    // A closing quote of a quoted key, spaces, then `=` or `:`.
    if s[j..].starts_with(['"', '\'']) {
        j += 1;
    }
    j += run(&s[j..], |c| c == ' ' || c == '\t');
    if !s[j..].starts_with(['=', ':']) {
        return None;
    }
    j += 1;
    j += run(&s[j..], |c| c == ' ' || c == '\t');
    let keep = j;
    // `Authorization: Bearer xyz`: keep the scheme visible.
    if let Some((k, skip)) = keyed_at(&s[j..]).filter(|_| {
        let w = &s[j..];
        let starts = |p: &str| w.get(..p.len()).is_some_and(|x| x.eq_ignore_ascii_case(p));
        starts("bearer ") || starts("basic ")
    }) {
        return Some((j + k, j + skip));
    }
    let n = match s[j..].chars().next() {
        Some(q @ ('"' | '\'')) => {
            let body = &s[j + 1..];
            let end = body.find(q).unwrap_or(body.len()).min(4096);
            if end == 0 {
                return None;
            }
            return Some((keep + 1, keep + 1 + end));
        }
        _ => run(&s[j..], token_char),
    };
    // `credential: one of the notes` is a sentence. Anything else is hidden, a plain word too: it
    // may be a password.
    let spaced = s[..j].ends_with([' ', '\t']) && s[..j].trim_end().ends_with(':');
    if spaced && prose(&s[j..], n) {
        return None;
    }
    (n > 0).then_some((keep, j + n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        redact(s, "•••")
    }

    #[test]
    fn token_shapes_at_word_starts_only() {
        assert_eq!(r("use xoxb-FAKE-0000-abc now"), "use xoxb-••• now");
        assert_eq!(r("(ghp_FAKEFAKEFAKE)"), "(ghp_•••)");
        assert_eq!(r("key AKIAFAKEFAKEFAKE1234"), "key AKIA•••");
        // pooltime's own keys and join codes (#678).
        for p in ["ptf_", "ptk_", "ptc_", "ptj1.", "ptj2."] {
            assert_eq!(
                r(&format!("use {p}FAKEFAKE0000 now")),
                format!("use {p}••• now")
            );
        }
        assert_eq!(r("proxy_key = \"FAKE\""), "proxy_key = \"•••\"");
        // Inside a word it is no token.
        assert_eq!(
            r("task-runner and disk-usage"),
            "task-runner and disk-usage"
        );
        assert_eq!(r("sk-ab"), "sk-ab", "too short to be a key");
    }

    #[test]
    fn a_long_name_with_dots_is_quick_and_still_masked() {
        let start = std::time::Instant::now();
        let long = "a.".repeat(200_000);
        assert_eq!(r(&long), long);
        assert_eq!(
            r(&format!("{long}token=FAKE123")),
            format!("{long}token=•••")
        );
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(20), "{took:?}");
        let word = "a".repeat(1000);
        assert_eq!(
            r(&format!("{word}_token=FAKE1")),
            format!("{word}_token=•••")
        );
        assert_eq!(r("my.app_token=FAKE1"), "my.app_token=•••");
    }

    #[test]
    fn values_after_credential_keys_in_any_syntax() {
        assert_eq!(r("token=FAKE123"), "token=•••");
        assert_eq!(r("GITHUB_TOKEN: FAKE123 next"), "GITHUB_TOKEN: ••• next");
        assert_eq!(
            r(r#"{"api_key": "FAKE 123", "x": 1}"#),
            r#"{"api_key": "•••", "x": 1}"#
        );
        assert_eq!(r("db-password = 'FAKE'"), "db-password = '•••'");
        assert_eq!(r("PASSWORD=FAKE"), "PASSWORD=•••");
        assert_eq!(
            r("Authorization: Bearer FAKEFAKE"),
            "Authorization: Bearer •••"
        );
        assert_eq!(
            r("authorization: bearer FAKEFAKE"),
            "authorization: bearer •••"
        );
        assert_eq!(r("curl -H 'BEARER FAKEFAKE'"), "curl -H 'BEARER •••'");
        // Words that merely contain a key name are left alone.
        assert_eq!(r("tokenizer=fast mytoken"), "tokenizer=fast mytoken");
        assert_eq!(r("the token is ready"), "the token is ready");
    }

    #[test]
    fn prose_after_a_credential_word_is_shown_and_a_value_is_not() {
        for t in [
            "Which credential: one of the notes names it?",
            "the password: see the wiki",
            "Token: none.",
            "auth: not needed, secret: the one in the vault",
            "credentials: (none)",
        ] {
            assert_eq!(r(t), t);
        }
        for (t, shown) in [
            ("password: hunter", "password: •••"),
            ("password: hunter is mine", "password: ••• is mine"),
            ("password: one2three", "password: •••"),
            ("password: one-two-three", "password: •••"),
            ("password: the.fake.value", "password: •••"),
            ("password: No!FAKE", "password: •••!FAKE"),
            ("password=one", "password=•••"),
            ("password:one", "password:•••"),
            (r#""password": "one""#, r#""password": "•••""#),
            ("token: see Bearer FAKEFAKE", "token: see Bearer •••"),
            (
                "credential: one of xoxb-FAKE-0000",
                "credential: one of xoxb-•••",
            ),
        ] {
            assert_eq!(r(t), shown, "{t}");
        }
    }

    #[test]
    fn jwts_and_pem_blocks() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJGQUtFIn0.FAKEsignatureFAKE";
        assert_eq!(r(&format!("jwt {jwt} end")), "jwt eyJ••• end");
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nFAKEFAKE\nFAKE\n-----END OPENSSH PRIVATE KEY-----";
        let out = r(&format!("key:\n{pem}\ndone"));
        assert!(!out.contains("FAKEFAKE"), "{out}");
        assert!(out.ends_with("done"));
        let cert = "-----BEGIN CERTIFICATE-----\nPUBLIC\n-----END CERTIFICATE-----";
        assert_eq!(r(cert), cert, "certificates are public");
    }

    #[test]
    fn a_prefix_is_the_start_of_the_whole() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nFAKE\n-----END RSA PRIVATE KEY-----";
        let text = format!("héllo token=FAKE1234 then {pem} and ghp_FAKEFAKEFAKE ✓ ").repeat(20);
        let whole = r(&text);
        for max in [
            0,
            1,
            5,
            6,
            7,
            30,
            100,
            101,
            500,
            whole.len() - 1,
            whole.len(),
            1 << 20,
        ] {
            let p = redact_prefix(&text, "•••", max);
            assert!(whole.starts_with(&p), "{max}");
            assert!(p.len() > max || p == whole, "{max}");
        }
        // A key block that starts in the prefix and ends far beyond it is still masked.
        let long = format!("x {}", pem.replace("FAKE", &"FAKE".repeat(10_000)));
        let p = redact_prefix(&long, "•••", 40);
        assert!(!p.contains("FAKEFAKE"), "{p}");
    }

    #[test]
    fn multibyte_text_survives() {
        assert_eq!(r("héllo — token=FAKE ✓"), "héllo — token=••• ✓");
    }
}
