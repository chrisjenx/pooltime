//! The one-line JSON message Claude Code writes to a peer's messaging socket (design spec,
//! "Verified facts" 5): parse it, rewrite its sender for the receiving machine, build notices.

use std::ops::Range;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

const TAG: &str = "<cross-session-message";
const CLOSE_TAG: &str = "</cross-session-message>";

#[derive(Debug, Clone)]
pub struct PeerLine {
    pub msg_id: String,
    /// `uds:<socket path>`
    pub from: String,
    pub from_mode: Option<String>,
    pub value: Value,
}

/// One `name="value"` attribute of the opening tag; `value` is the byte range of the raw
/// (still XML-escaped) value inside `content`.
struct Attr {
    name: String,
    value: Range<usize>,
}

/// The opening tag's attributes, and the byte offset of its closing `>`.
fn open_tag(content: &str) -> Result<(Vec<Attr>, usize)> {
    let Some(rest) = content.strip_prefix(TAG) else {
        bail!("no cross-session-message tag");
    };
    if !rest.starts_with(|c: char| c.is_ascii_whitespace()) {
        bail!("no cross-session-message tag");
    }
    let b = content.as_bytes();
    let mut i = TAG.len();
    let mut attrs = Vec::new();
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            bail!("unterminated cross-session-message tag");
        }
        if b[i] == b'>' {
            return Ok((attrs, i));
        }
        let name_start = i;
        while i < b.len() && b[i] != b'=' && b[i] != b'>' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let name = content[name_start..i].to_string();
        if name.is_empty() || b.get(i) != Some(&b'=') || b.get(i + 1) != Some(&b'"') {
            bail!("malformed cross-session-message attribute");
        }
        let vstart = i + 2;
        let Some(len) = content[vstart..].find('"') else {
            bail!("unterminated cross-session-message attribute");
        };
        let vend = vstart + len;
        attrs.push(Attr {
            name,
            value: vstart..vend,
        });
        i = vend + 1;
        if let [.., last] = attrs.as_slice() {
            let dup = matches!(last.name.as_str(), "from" | "from-name" | "from-mode")
                && attrs[..attrs.len() - 1].iter().any(|a| a.name == last.name);
            if dup {
                bail!("duplicate {} attribute", last.name);
            }
        }
    }
}

fn attr<'a>(attrs: &'a [Attr], name: &str) -> Option<&'a Attr> {
    attrs.iter().find(|a| a.name == name)
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Accepts only: JSON object, msgV == 1, type == "user", message.content a string starting with
/// `<cross-session-message ` whose opening tag has from="uds:…", and top-level from == that value.
pub fn parse(line: &str) -> Result<PeerLine> {
    let value: Value = serde_json::from_str(line.trim_end_matches(['\n', '\r']))
        .context("peer line is not JSON")?;
    if !value.is_object() {
        bail!("peer line is not a JSON object");
    }
    if value.get("msgV").and_then(Value::as_u64) != Some(1) {
        bail!("unsupported msgV");
    }
    if value.get("type").and_then(Value::as_str) != Some("user") {
        bail!("unsupported message type");
    }
    let content = value
        .pointer("/message/content")
        .and_then(Value::as_str)
        .context("message content is not a string")?;
    let (attrs, _) = open_tag(content)?;
    let tag_from = attr(&attrs, "from").context("tag has no from")?;
    let tag_from = xml_unescape(&content[tag_from.value.clone()]);
    if attr(&attrs, "from-name").is_none() {
        bail!("tag has no from-name");
    }
    if !tag_from.starts_with("uds:") || tag_from.len() == 4 {
        bail!("tag from is not a uds address");
    }
    if value.get("from").and_then(Value::as_str) != Some(tag_from.as_str()) {
        bail!("top-level from does not match the tag");
    }
    let msg_id = value
        .get("msg_id")
        .and_then(Value::as_str)
        .context("no msg_id")?
        .to_string();
    let from_mode = attr(&attrs, "from-mode").map(|a| xml_unescape(&content[a.value.clone()]));
    Ok(PeerLine {
        msg_id,
        from: tag_from,
        from_mode,
        value,
    })
}

/// Replaces top-level `from`, the opening tag's `from="…"` and `from-name="…"` (XML-escaped);
/// every other byte of content (hop-chain, from-mode, body) and every other field unchanged.
/// Returns one line without the trailing newline.
pub fn rewrite(p: &PeerLine, new_sock: &Path, new_name: &str) -> Result<String> {
    let new_from = format!("uds:{}", new_sock.display());
    let mut value = p.value.clone();
    let content = value
        .pointer("/message/content")
        .and_then(Value::as_str)
        .context("message content is not a string")?
        .to_string();
    let (attrs, _) = open_tag(&content)?;
    let from = attr(&attrs, "from").context("tag has no from")?;
    let esc_from = xml_escape(&new_from);
    let esc_name = xml_escape(new_name);
    // Edits as (range, replacement), applied right to left.
    let mut edits: Vec<(Range<usize>, String)> = vec![(from.value.clone(), esc_from)];
    let name = attr(&attrs, "from-name").context("tag has no from-name")?;
    edits.push((name.value.clone(), esc_name));
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = content;
    for (r, s) in edits {
        out.replace_range(r, &s);
    }
    value["message"]["content"] = Value::String(out);
    value["from"] = Value::String(new_from);
    serde_json::to_string(&value).context("serialise peer line")
}

fn new_msg_id() -> String {
    let mut b = crate::util::random_hex(16).into_bytes();
    b[12] = b'4'; // version 4
    b[16] = b"89ab"[(b[16] % 4) as usize]; // RFC 4122 variant
    let h = String::from_utf8(b).expect("hex is ascii");
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// A fresh message (new uuid msg_id, msgV 1, priority "next", no config_dir_id) from `from_sock`.
pub fn notice(from_sock: &Path, from_name: &str, from_mode: &str, text: &str) -> String {
    let from = format!("uds:{}", from_sock.display());
    let content = format!(
        "{TAG} from=\"{}\" from-name=\"{}\" from-mode=\"{}\">\n{text}\n{CLOSE_TAG}",
        xml_escape(&from),
        xml_escape(from_name),
        xml_escape(from_mode),
    );
    json!({
        "msgV": 1,
        "msg_id": new_msg_id(),
        "type": "user",
        "message": {"role": "user", "content": content},
        "priority": "next",
        "from": from,
    })
    .to_string()
}

/// `uds:/x.sock` → `/x.sock`.
pub fn socket_of(from: &str) -> Option<PathBuf> {
    from.strip_prefix("uds:")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = r#"{"msgV":1,"msg_id":"00000000-0000-4000-8000-000000000001","type":"user","message":{"role":"user","content":"<cross-session-message from=\"uds:/tmp/cc-socks/10001.sock\" from-name=\"spike-a\" from-mode=\"bypass\">\npong D\n</cross-session-message>"},"priority":"next","from":"uds:/tmp/cc-socks/10001.sock","config_dir_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#;
    const REPLY: &str = r#"{"msgV":1,"msg_id":"00000000-0000-4000-8000-000000000001","type":"user","message":{"role":"user","content":"<cross-session-message from=\"uds:/tmp/cc-socks/10001.sock\" hop-chain=\"0a0b0c0d0e0f101112131415\" from-name=\"spike-a\" from-mode=\"bypass\">\npong D\n</cross-session-message>"},"priority":"next","from":"uds:/tmp/cc-socks/10001.sock","config_dir_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}"#;

    fn content(v: &Value) -> &str {
        v["message"]["content"].as_str().unwrap()
    }

    #[test]
    fn parses_a_claude_code_line() {
        for l in [FIRST, REPLY, &format!("{REPLY}\n")] {
            let p = parse(l).unwrap();
            assert_eq!(p.msg_id, "00000000-0000-4000-8000-000000000001");
            assert_eq!(p.from, "uds:/tmp/cc-socks/10001.sock");
            assert_eq!(p.from_mode.as_deref(), Some("bypass"));
        }
        assert_eq!(
            socket_of("uds:/tmp/cc-socks/1.sock"),
            Some(PathBuf::from("/tmp/cc-socks/1.sock"))
        );
        assert_eq!(socket_of("/tmp/x.sock"), None);
        assert_eq!(socket_of("uds:"), None);
    }

    #[test]
    fn rejects_other_shapes() {
        let bad = [
            FIRST.replace("\"msgV\":1", "\"msgV\":2"),
            FIRST.replace("\"type\":\"user\"", "\"type\":\"assistant\""),
            FIRST.replace(
                r#""content":"<cross-session-message"#,
                r#""content":["x"],"x":"<cross-session-message"#,
            ),
            FIRST.replace(
                "\"from\":\"uds:/tmp/cc-socks/10001.sock\",\"config",
                "\"from\":\"uds:/tmp/cc-socks/1.sock\",\"config",
            ),
            FIRST.replace("<cross-session-message", "<other-message"),
            FIRST.replace("<cross-session-message from", "<cross-session-messagefrom"),
            FIRST.replace(
                "from=\\\"uds:/tmp/cc-socks/10001.sock\\\" from-name",
                "from-name",
            ),
            FIRST.replace("from=\\\"uds:", "from=\\\"/"),
            "[1]".to_string(),
            "not json".to_string(),
            String::new(),
        ];
        for l in &bad {
            assert!(parse(l).is_err(), "should reject: {l}");
        }
    }

    #[test]
    fn rejects_missing_from_name() {
        let l = FIRST.replace(" from-name=\\\"spike-a\\\"", "");
        assert!(!l.contains("from-name"));
        assert!(parse(&l).is_err());
        let mut p = parse(FIRST).unwrap();
        p.value["message"]["content"] = Value::String(
            "<cross-session-message from=\"uds:/tmp/cc-socks/10001.sock\" from-mode=\"bypass\">\nx\n</cross-session-message>".into(),
        );
        assert!(rewrite(&p, Path::new("/tmp/cc-socks/42.sock"), "n").is_err());
    }

    #[test]
    fn rejects_duplicate_from_attributes() {
        for (from, dup) in [
            (
                "from=\\\"uds:/tmp/cc-socks/10001.sock\\\"",
                " from=\\\"uds:/tmp/cc-socks/1.sock\\\"",
            ),
            ("from-name=\\\"spike-a\\\"", " from-name=\\\"b\\\""),
            ("from-mode=\\\"bypass\\\"", " from-mode=\\\"prompting\\\""),
        ] {
            let l = FIRST.replacen(from, &format!("{from}{dup}"), 1);
            assert_ne!(l, FIRST);
            assert!(parse(&l).is_err(), "should reject: {l}");
        }
    }

    #[test]
    fn rewrite_changes_only_from_and_name() {
        for src in [FIRST, REPLY] {
            let p = parse(src).unwrap();
            let out = rewrite(&p, Path::new("/tmp/cc-socks/42.sock"), "laptop-helper").unwrap();
            assert!(!out.contains('\n'));
            let v: Value = serde_json::from_str(&out).unwrap();
            let o: Value = serde_json::from_str(src).unwrap();
            assert_eq!(v["from"], "uds:/tmp/cc-socks/42.sock");
            for k in ["msgV", "msg_id", "type", "priority", "config_dir_id"] {
                assert_eq!(v[k], o[k], "{k}");
            }
            assert_eq!(v["message"]["role"], "user");
            let expect = content(&o)
                .replace("uds:/tmp/cc-socks/10001.sock", "uds:/tmp/cc-socks/42.sock")
                .replace("from-name=\"spike-a\"", "from-name=\"laptop-helper\"");
            assert_eq!(content(&v), expect);
            assert!(content(&v).contains("from-mode=\"bypass\""));
            assert!(content(&v).ends_with(">\npong D\n</cross-session-message>"));
            assert_eq!(
                content(&v).contains("hop-chain=\"0a0b0c0d0e0f101112131415\""),
                src == REPLY
            );
            // Same top-level key order as the input.
            let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
            assert_eq!(keys(&v), keys(&o));
            // And the result is itself a valid peer line.
            assert_eq!(parse(&out).unwrap().from, "uds:/tmp/cc-socks/42.sock");
        }
    }

    #[test]
    fn rewrite_escapes_names() {
        let p = parse(REPLY).unwrap();
        let out = rewrite(
            &p,
            Path::new("/tmp/cc-socks/42.sock"),
            "a \"b\" <c> & d (mini-1)",
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(content(&v).contains(
            "from-name=\"a &quot;b&quot; &lt;c&gt; &amp; d (mini-1)\" from-mode=\"bypass\">"
        ));
        let back = parse(&out).unwrap();
        assert_eq!(back.from_mode.as_deref(), Some("bypass"));
    }

    #[test]
    fn rewrite_keeps_bodies_that_look_like_tags() {
        let src = REPLY.replace(
            "pong D",
            "from=\\\"uds:/evil\\\" from-name=\\\"x\\\" > </cross-session-message>",
        );
        let p = parse(&src).unwrap();
        let out = rewrite(&p, Path::new("/tmp/cc-socks/42.sock"), "n").unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(content(&v).contains("\nfrom=\"uds:/evil\" from-name=\"x\" > </cross"));
    }

    #[test]
    fn notice_parses_back() {
        let text =
            "mini-1 timed out; it may still arrive. this is an automatic notice, don't reply";
        let l = notice(
            Path::new("/tmp/cc-socks/9.sock"),
            "mini-1 <x>",
            "bypass",
            text,
        );
        assert!(!l.contains('\n'));
        let p = parse(&l).unwrap();
        assert_eq!(p.from, "uds:/tmp/cc-socks/9.sock");
        assert_eq!(p.from_mode.as_deref(), Some("bypass"));
        let c = content(&p.value);
        assert!(c.contains("from-name=\"mini-1 &lt;x&gt;\""));
        assert!(c.ends_with("this is an automatic notice, don't reply\n</cross-session-message>"));
        assert_eq!(p.value["priority"], "next");
        assert_eq!(p.value["msgV"], 1);
        assert!(p.value.get("config_dir_id").is_none());
        // uuid v4 shape, and fresh each time.
        let id = &p.msg_id;
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert!("89ab".contains(id.as_bytes()[19] as char));
        assert!(id.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
        let l2 = notice(Path::new("/tmp/cc-socks/9.sock"), "m", "bypass", text);
        assert_ne!(parse(&l2).unwrap().msg_id, *id);
    }
}
