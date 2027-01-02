//! A question's pictures in the browser: on one page, with what is said around them.

use std::fmt::Write as _;

use base64::Engine;

use super::super::client::Client;
use crate::fsutil;

/// The most of all pictures of one question.
const MAX: usize = 60 << 20;

/// What is to be shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Show {
    pub title: String,
    pub text: String,
    /// What a session wrote about it, laid out.
    pub message: String,
    pub pictures: Vec<Picture>,
    /// Other files: what each is called, and where the browser finds it.
    pub files: Vec<(String, Option<String>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    /// The machine and the session that have it, unless that is gone.
    pub from: Option<(String, String)>,
    pub path: String,
    pub caption: String,
    /// The server's copy of it: list, question and place (from 1). It outlives the session.
    pub copy: Option<(String, u64, usize)>,
}

/// Fetch them and open the page; an error says why there is none.
pub async fn open(client: &Client, show: Show) -> Result<(), String> {
    let mut all = Vec::new();
    let mut size = 0;
    for p in &show.pictures {
        let got = match (&p.copy, &p.from) {
            (Some((list, n, at)), _) => client.question_picture(list, *n, *at).await,
            (None, Some((machine, session))) => {
                let got = client.file(machine, &p.path, Some(session)).await;
                got.map(|(bytes, _)| bytes)
            }
            (None, None) => {
                all.push(Err("the session that has it is gone".into()));
                continue;
            }
        };
        let got = got.map_err(|e| {
            crate::fleet::retry::refused(&e).map_or_else(|| format!("{e:#}"), |r| r.message.clone())
        });
        size += got.as_ref().map_or(0, |b| b.len());
        if size > MAX {
            return Err("The pictures are too large to show together.".into());
        }
        all.push(got);
    }
    if show.files.is_empty() && all.iter().all(Result::is_err) {
        let why = all.into_iter().find_map(Result::err).unwrap_or_default();
        return Err(format!("The pictures can't be shown: {why}"));
    }
    let html = page(&show, &all);
    let dir = std::env::temp_dir().join("pooltime-view-pages");
    const WRITE: &str = "The page with the pictures can't be written here.";
    tokio::task::spawn_blocking(move || {
        if !fsutil::ensure_private_dir(&dir) {
            return Err(WRITE);
        }
        // The ones before this may still be open, but not for days.
        for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let age = old.metadata().and_then(|m| m.modified()).ok();
            let age = age.and_then(|t| t.elapsed().ok());
            if age.is_some_and(|a| a.as_secs() > 24 * 3600) {
                let _ = std::fs::remove_file(old.path());
            }
        }
        let path = dir.join(format!("{}.html", crate::util::random_hex(8)));
        fsutil::atomic_write(&path, html.as_bytes(), 0o600).map_err(|_| WRITE)?;
        let url = format!("file://{}", path.display());
        if crate::cli::client::open_browser(&url) {
            return Ok(());
        }
        let _ = std::fs::remove_file(&path);
        Err("There is no browser here to show the pictures in.")
    })
    .await
    .map_err(|_| WRITE)
    .and_then(|r| r)
    .map_err(str::to_owned)
}

fn escaped(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;").replace('"', "&quot;")
}

/// The kind of picture `path` is, by how it ends. An SVG shown as an image runs no script.
pub fn kind(path: &str) -> Option<&'static str> {
    let end = path.rsplit('.').next()?.to_ascii_lowercase();
    Some(match end.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => return None,
    })
}

fn page(show: &Show, all: &[Result<bytes::Bytes, String>]) -> String {
    let title = escaped(&show.title);
    let mut out = format!(
        "<!doctype html><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" \
         content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'\">\
         <meta name=\"viewport\" content=\"width=device-width\"><title>{title}</title><style>\
         body{{font:16px/1.5 system-ui;margin:2rem;background:#141414;color:#ddd}}\
         h1{{font-size:1.3rem;color:#fff}}p,pre{{white-space:pre-wrap;max-width:62rem}}\
         main{{display:flex;flex-wrap:wrap;gap:2rem}}figure{{margin:0}}\
         a{{color:#7bf}}img{{max-width:min(100%,60rem);border:1px solid #444}}figcaption{{color:#999}}\
         </style><h1>{title}</h1><p>{}</p><pre>{}</pre><main>",
        escaped(&show.text),
        escaped(&show.message)
    );
    for (p, got) in show.pictures.iter().zip(all) {
        let name = match p.caption.is_empty() {
            true => p.path.rsplit('/').next().unwrap_or_default(),
            false => &p.caption,
        };
        let name = escaped(name);
        let _ = match (got, kind(&p.path)) {
            (Ok(bytes), Some(kind)) => {
                let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                write!(
                    out,
                    "<figure><figcaption>{name}</figcaption>\
                     <img alt=\"{name}\" src=\"data:{kind};base64,{data}\"></figure>"
                )
            }
            (Ok(_), None) => write!(out, "<figure>{name}: not a picture</figure>"),
            (Err(why), _) => write!(out, "<figure>{name}: {}</figure>", escaped(why)),
        };
    }
    out += "</main>";
    for (name, link) in &show.files {
        let name = escaped(name);
        let _ = match link {
            Some(link) => write!(out, "<p><a href=\"{}\">{name}</a></p>", escaped(link)),
            None => write!(out, "<p>{name}: can't be opened from here</p>"),
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_shows_each_picture_and_runs_nothing() {
        let one = |path: &str, caption: &str| Picture {
            from: Some(("m".into(), "s".into())),
            path: path.into(),
            caption: caption.into(),
            copy: None,
        };
        let show = Show {
            title: "Like <this>?".into(),
            text: "Today & new".into(),
            message: "What it <wrote>".into(),
            files: vec![
                ("prices.md".into(), Some("http://127.0.0.1:9/a?b&c".into())),
                ("other.md".into(), None),
            ],
            pictures: vec![
                one("/a/today.png", "today"),
                one("/a/new.svg", "\"new\""),
                one("/a/run.html", ""),
                one("/a/gone.png", ""),
            ],
        };
        let bytes = || Ok(bytes::Bytes::from_static(b"png"));
        let html = page(&show, &[bytes(), bytes(), bytes(), Err("gone".into())]);
        assert!(html.contains("Like &lt;this&gt;?") && html.contains("Today &amp; new"));
        assert!(html.contains("src=\"data:image/png;base64,cG5n\""));
        assert!(html.contains("&quot;new&quot;") && html.contains("data:image/svg+xml"));
        assert!(html.contains("run.html: not a picture") && html.contains("gone.png: gone"));
        assert!(html.contains("default-src 'none'") && html.contains("What it &lt;wrote&gt;"));
        assert!(html.contains("<a href=\"http://127.0.0.1:9/a?b&amp;c\">prices.md</a>"));
        assert!(html.contains("other.md: can't be opened from here"));
    }
}
