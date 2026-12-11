//! Masking credentials in text that goes to Slack, and short-text helpers.

/// Prefixes after which a credential usually follows (the list the standalone notifier used).
pub const SECRET_PREFIXES: &[&str] = &[
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xapp-",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "sk-",
    "sk_live_",
    "AKIA",
    "AIza",
    "Bearer ",
    "password=",
    "passwd=",
    "token=",
    "secret=",
    "api_key=",
    "apikey=",
    "PASSWORD=",
    "TOKEN=",
    "SECRET=",
];

/// Mask anything that looks like a credential following a known prefix (4+ characters).
pub fn redact(s: &str) -> String {
    let mut out = s.to_string();
    for p in SECRET_PREFIXES {
        let mut from = 0;
        while let Some(rel) = out[from..].find(p) {
            let start = from + rel + p.len();
            let end = out[start..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || "-_./+=:•".contains(c)))
                .map_or(out.len(), |e| start + e);
            if end - start >= 4 {
                out.replace_range(start..end, "•••");
            }
            from = (start + 3).min(out.len());
            while !out.is_char_boundary(from) {
                from += 1;
            }
        }
    }
    out
}

/// At most `max` characters, with `…` when cut.
pub fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!(
            "{}…",
            s.chars().take(max.saturating_sub(1)).collect::<String>()
        )
    }
}

/// Whitespace runs collapsed to single spaces.
pub fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_tokens_after_prefixes() {
        assert_eq!(
            redact("curl -H 'Bearer xoxb-FAKE-abc' x"),
            "curl -H 'Bearer •••' x"
        );
        assert_eq!(redact("TOKEN=abcd1234 run"), "TOKEN=••• run");
        assert_eq!(redact("use xapp-FAKE-1 now"), "use xapp-••• now");
        assert_eq!(redact("ghp_FAKEFAKE"), "ghp_•••");
    }

    #[test]
    fn leaves_short_values_and_plain_text() {
        assert_eq!(redact("sk-ab"), "sk-ab");
        assert_eq!(redact("plain text"), "plain text");
        assert_eq!(redact("ünïcode token=é"), "ünïcode token=é");
    }

    #[test]
    fn cut_and_one_line() {
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(cut("abc", 4), "abc");
        assert_eq!(one_line(" a \n b\tc "), "a b c");
    }
}
