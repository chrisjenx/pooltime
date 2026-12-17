//! Clickable files from remote sessions. A session shows paths on its own machine; while it is
//! open, [`rewrite`] points its `file://` links and bare absolute file paths at a loopback server
//! in the view ([`serve`]), which fetches the file through the fleet server and hands it to the
//! browser. Any terminal opens an `http://` link, so no custom URL scheme is needed.

use std::net::SocketAddr;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;

use super::client::Client;

const ST: &[u8] = b"\x1b\\";
/// Where absolute paths a session shows usually start; anything else is left alone.
const PATH_STARTS: &[&str] = &["/Users/", "/home/", "/tmp/", "/private/", "/var/", "/opt/"];

/// Serve fetched files on `127.0.0.1` until the runtime ends. Returns the links' base,
/// `http://127.0.0.1:<port>/<token>`; a link is `<base>/<machine>/<session><absolute path>`
/// ([`base`]), the session being the one shown (`-` for none), whose transcript's references the
/// agent opens too.
pub async fn serve(client: Client) -> std::io::Result<String> {
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
    let port = listener.local_addr()?.port();
    let token = crate::util::random_hex(16);
    let app = Router::new()
        .route(
            &format!("/{token}/{{machine}}/{{session}}/{{*path}}"),
            get(fetch),
        )
        .with_state((client, token.clone()));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(format!("http://127.0.0.1:{port}/{token}"))
}

/// The links' base for `session` on `machine` ([`serve`]'s base given).
pub fn base(served: &str, machine: &str, session: &str) -> String {
    let session = if session.is_empty() { "-" } else { session };
    format!(
        "{served}/{}/{}",
        crate::cli::client::seg(machine),
        crate::cli::client::seg(session)
    )
}

async fn fetch(
    State((client, token)): State<(Client, String)>,
    headers: HeaderMap,
    Path((machine, session, path)): Path<(String, String, String)>,
) -> Response {
    // A page served under another name (DNS rebinding) cannot read these.
    let host = headers
        .get("host")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if !host.starts_with("127.0.0.1:") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let path = format!("/{path}");
    let sid = Some(session.as_str()).filter(|s| *s != "-");
    match client.file(&machine, &path, sid).await {
        // Found elsewhere (a name the session wrote in another folder): shown from where it is,
        // so a page's relative links resolve there.
        Ok((_, Some(at))) if at != path && at.starts_with('/') => {
            let to = format!(
                "/{token}/{}/{}{}",
                crate::cli::client::seg(&machine),
                crate::cli::client::seg(&session),
                String::from_utf8_lossy(&encode(at.as_bytes()))
            );
            match HeaderValue::from_str(&to) {
                Ok(v) => (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, v)]).into_response(),
                Err(_) => StatusCode::NOT_FOUND.into_response(),
            }
        }
        Ok((bytes, _)) => (file_headers(content_type(&path, &bytes)), bytes).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            file_headers("text/plain; charset=utf-8"),
            format!("{path} on {machine}: {e:#}"),
        )
            .into_response(),
    }
}

/// Headers for a file from a machine. Every machine's files share this one origin, so a page
/// must not run as it (its scripts could read other machines' files): `sandbox` gives HTML and
/// SVG an opaque origin without scripts, and `nosniff` keeps text from being taken for HTML.
/// PDFs are left unsandboxed because browsers refuse to show them so; their viewer runs in its
/// own origin, not this one.
fn file_headers(content_type: &'static str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if content_type != "application/pdf" {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox"),
        );
    }
    h
}

fn content_type(path: &str, bytes: &[u8]) -> &'static str {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("js" | "mjs") => "text/javascript",
        Some("json") => "application/json",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        _ if std::str::from_utf8(bytes).is_ok() => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// `out` with its `file://` hyperlinks and bare absolute file paths pointed at `base` (the link
/// base plus the machine). Escape sequences and the text of existing links stay as they are; a
/// sequence or path split across two reads is left alone.
pub fn rewrite(out: &[u8], base: &str) -> Vec<u8> {
    let mut res = Vec::with_capacity(out.len());
    let mut in_link = false;
    // Just past an escape sequence (a colour change before a path, say).
    let mut after_escape = false;
    let mut i = 0;
    while i < out.len() {
        if out[i] == 0x1b {
            let end = escape_end(out, i);
            let seq = &out[i..end];
            match osc8_uri(seq) {
                Some(uri) => {
                    in_link = !uri.is_empty();
                    match uri.strip_prefix(b"file://") {
                        Some(rest) => {
                            let path = &rest[rest.iter().position(|&b| b == b'/').unwrap_or(0)..];
                            let params_end = seq.len() - uri.len() - terminator_len(seq);
                            res.extend_from_slice(&seq[..params_end]);
                            res.extend_from_slice(base.as_bytes());
                            res.extend_from_slice(path);
                            res.extend_from_slice(&seq[seq.len() - terminator_len(seq)..]);
                        }
                        None => res.extend_from_slice(seq),
                    }
                }
                None => res.extend_from_slice(seq),
            }
            i = end;
            after_escape = true;
            continue;
        }
        if !in_link && out[i] == b'/' && starts_path(out, i, after_escape) {
            if let Some(len) = path_len(&out[i..]) {
                let path = &out[i..i + len];
                res.extend_from_slice(b"\x1b]8;;");
                res.extend_from_slice(base.as_bytes());
                res.extend_from_slice(&encode(path));
                res.extend_from_slice(ST);
                res.extend_from_slice(path);
                res.extend_from_slice(b"\x1b]8;;");
                res.extend_from_slice(ST);
                i += len;
                after_escape = false;
                continue;
            }
        }
        res.push(out[i]);
        i += 1;
        after_escape = false;
    }
    res
}

/// End (exclusive) of the escape sequence at `i`: CSI to its final byte, OSC/DCS to BEL or ST,
/// anything else two bytes. An unfinished sequence runs to the end of `out`.
fn escape_end(out: &[u8], i: usize) -> usize {
    match out.get(i + 1) {
        Some(b'[') => out[i + 2..]
            .iter()
            .position(|b| (0x40..=0x7e).contains(b))
            .map_or(out.len(), |p| i + 3 + p),
        Some(b']' | b'P' | b'_') => {
            let mut j = i + 2;
            while j < out.len() {
                if out[j] == 0x07 {
                    return j + 1;
                }
                if out[j] == 0x1b && out.get(j + 1) == Some(&b'\\') {
                    return j + 2;
                }
                j += 1;
            }
            out.len()
        }
        Some(_) => i + 2,
        None => out.len(),
    }
}

fn terminator_len(seq: &[u8]) -> usize {
    if seq.ends_with(ST) {
        2
    } else if seq.ends_with(b"\x07") {
        1
    } else {
        0
    }
}

/// The URI of a complete OSC 8 hyperlink sequence (empty when it closes a link).
fn osc8_uri(seq: &[u8]) -> Option<&[u8]> {
    let body = seq.strip_prefix(b"\x1b]8;")?;
    let t = terminator_len(seq);
    if t == 0 {
        return None;
    }
    let body = &body[..body.len() - t];
    let semi = body.iter().position(|&b| b == b';')?;
    Some(&body[semi + 1..])
}

fn starts_path(out: &[u8], i: usize, after_escape: bool) -> bool {
    let before_ok = i == 0
        || after_escape
        || matches!(
            out[i - 1],
            b' ' | b'\t' | b'(' | b'[' | b'`' | b'"' | b'\'' | b'\n' | b'\r' | b':' | b'='
        );
    before_ok
        && PATH_STARTS
            .iter()
            .any(|p| out[i..].starts_with(p.as_bytes()))
}

/// Length of the file path at the start of `s`: up to whitespace, a quote, a bracket or an
/// escape, minus trailing punctuation, and only when its last part has an extension.
fn path_len(s: &[u8]) -> Option<usize> {
    let mut len = s
        .iter()
        .position(|&b| {
            b <= b' '
                || matches!(
                    b,
                    b'"' | b'\'' | b'`' | b'<' | b'>' | b'(' | b')' | b'[' | b']' | 0x7f
                )
        })
        .unwrap_or(s.len());
    while len > 0 && matches!(s[len - 1], b'.' | b',' | b':' | b';' | b'!' | b'?') {
        len -= 1;
    }
    let name = &s[s[..len].iter().rposition(|&b| b == b'/')? + 1..len];
    let dot = name.iter().rposition(|&b| b == b'.')?;
    let ext = &name[dot + 1..];
    (dot > 0 && (1..=8).contains(&ext.len()) && ext.iter().all(u8::is_ascii_alphanumeric))
        .then_some(len)
}

/// Percent-encode a path for a URL, keeping `/` and unreserved characters.
fn encode(path: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len());
    for &b in path {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(b);
        } else {
            out.extend_from_slice(format!("%{b:02X}").as_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://127.0.0.1:9/t/mini";

    fn rw(s: &str) -> String {
        String::from_utf8(rewrite(s.as_bytes(), BASE)).unwrap()
    }

    fn link(uri: &str, text: &str) -> String {
        format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\")
    }

    #[test]
    fn a_links_base_names_the_machine_and_the_session() {
        assert_eq!(
            base("http://127.0.0.1:9/t", "mini 1", "s-1"),
            "http://127.0.0.1:9/t/mini%201/s-1"
        );
        assert_eq!(
            base("http://127.0.0.1:9/t", "mini", ""),
            "http://127.0.0.1:9/t/mini/-"
        );
    }

    #[test]
    fn file_hyperlinks_point_at_the_view() {
        assert_eq!(
            rw(&link("file:///Users/me/app/shot%201.png", "shot")),
            link(
                "http://127.0.0.1:9/t/mini/Users/me/app/shot%201.png",
                "shot"
            )
        );
        assert_eq!(
            rw("\x1b]8;id=1;file://mini.lan/tmp/a.html\x07x\x1b]8;;\x07"),
            "\x1b]8;id=1;http://127.0.0.1:9/t/mini/tmp/a.html\x07x\x1b]8;;\x07"
        );
        let web = link("https://example.com/Users/x.png", "/Users/me/a.png");
        assert_eq!(rw(&web), web, "other links and their text are kept");
    }

    #[test]
    fn bare_file_paths_become_links() {
        assert_eq!(
            rw("saved to /Users/me/app/build/mock.png."),
            format!(
                "saved to {}.",
                link(
                    "http://127.0.0.1:9/t/mini/Users/me/app/build/mock.png",
                    "/Users/me/app/build/mock.png"
                )
            )
        );
        assert_eq!(
            rw("(`/tmp/r e.txt`)"),
            format!("(`{} e.txt`)", "/tmp/r"),
            "a path ends at a space; one without an extension is left alone"
        );
        assert_eq!(
            rw("see /tmp/a b.log"),
            "see /tmp/a b.log",
            "a path without an extension before the space is left alone"
        );
        assert_eq!(
            rw("dir /Users/me/app/ and a/Users/x.png"),
            "dir /Users/me/app/ and a/Users/x.png"
        );
    }

    #[test]
    fn escape_sequences_are_never_touched() {
        let s = "\x1b[38;5;2m/Users/me/x.png\x1b[0m \x1b]0;/Users/me/t.txt\x07";
        let out = rw(s);
        assert!(out.starts_with("\x1b[38;5;2m\x1b]8;;http://127.0.0.1:9/t/mini/Users/me/x.png"));
        assert!(
            out.ends_with("\x1b[0m \x1b]0;/Users/me/t.txt\x07"),
            "{out:?}"
        );
    }

    #[test]
    fn served_files_are_sandboxed_and_never_sniffed() {
        for ct in [
            "text/html; charset=utf-8",
            "image/svg+xml",
            "text/plain; charset=utf-8",
        ] {
            let h = file_headers(ct);
            assert_eq!(h[header::CONTENT_TYPE], ct);
            assert_eq!(h[header::CONTENT_SECURITY_POLICY], "sandbox", "{ct}");
            assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        }
        let pdf = file_headers("application/pdf");
        assert!(pdf.get(header::CONTENT_SECURITY_POLICY).is_none());
        assert_eq!(pdf[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn content_types_follow_the_extension_then_the_bytes() {
        assert_eq!(content_type("/a/b.PNG", b""), "image/png");
        assert_eq!(content_type("/a/b.html", b""), "text/html; charset=utf-8");
        assert_eq!(
            content_type("/a/b.log", b"hello"),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            content_type("/a/b.bin", &[0xff, 0xfe]),
            "application/octet-stream"
        );
    }
}
