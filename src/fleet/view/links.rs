//! Clickable files from remote sessions. A session shows paths on its own machine; while it is
//! open, [`Rewrite`] points its `file://` links, its links to relative paths and the file paths
//! it prints (absolute, `~/…`, or relative to the session's folder, with an optional `:LINE`) at
//! a loopback server in the view ([`Links`]: one port per session, each its own origin), which
//! fetches the file through the fleet server and hands it to the browser. Any terminal opens an
//! `http://` link, so no custom URL scheme is needed. The peek box links the paths it shows the
//! same way ([`refs`]).

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use rand::RngExt;
use tokio::sync::oneshot;

use super::client::Client;

const ST: &[u8] = b"\x1b\\";
/// Where absolute paths a session shows usually start; anything else is left alone.
const PATH_STARTS: &[&str] = &["/Users/", "/home/", "/tmp/", "/private/", "/var/", "/opt/"];
/// What a relative name must end with to be taken for a file (`notes.md`, `src/app.rs:12`).
/// Absolute paths take any short extension; a bare word with a dot is too often something else
/// (`e.g.`, `example.com`, `v1.2`), so only these count.
const NAMED_EXTS: &[&str] = &[
    "html", "htm", "md", "markdown", "mdx", "txt", "log", "csv", "tsv", "json", "jsonl", "yaml",
    "yml", "toml", "xml", "ini", "cfg", "conf", "rs", "go", "py", "rb", "js", "mjs", "cjs", "ts",
    "tsx", "jsx", "java", "kt", "kts", "swift", "c", "h", "cc", "cpp", "hpp", "cs", "php", "sh",
    "bash", "zsh", "fish", "sql", "graphql", "proto", "css", "scss", "sass", "less", "vue",
    "svelte", "astro", "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "pdf", "mp4", "mov",
    "webm", "mp3", "wav", "lock", "gradle", "tf", "dart", "ex", "exs", "erl", "hs", "lua", "patch",
    "diff", "ipynb", "plist",
];
/// Longest unfinished word [`tail_len`] holds back for the next read.
const TAIL_MAX: usize = 1024;

/// Where a session's file references point.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    /// The session's links' base on the view's link server ([`Links::base`]); none for a
    /// session on the view's own machine, whose links are plain `file://` ones.
    pub base: Option<String>,
    /// The session's folder, which relative paths are joined to; empty leaves them alone.
    pub cwd: String,
}

impl Target {
    /// A session on the view's own machine.
    pub fn local(cwd: &str) -> Target {
        Target {
            base: None,
            cwd: cwd.to_owned(),
        }
    }

    /// The link to `path` (absolute, or `~/…` for the session machine's home), at `line`.
    fn url(&self, path: &[u8], line: Option<u32>) -> Option<String> {
        match &self.base {
            Some(base) => {
                let mut url = base.clone();
                if !path.starts_with(b"/") {
                    url.push('/');
                }
                url.push_str(&String::from_utf8_lossy(&encode(path)));
                if let Some(n) = line {
                    url.push_str(&format!("?line={n}#L{n}"));
                }
                Some(url)
            }
            None => {
                let path = match path.strip_prefix(b"~/") {
                    Some(rest) => {
                        let home = std::env::var("HOME").ok().filter(|h| h.starts_with('/'))?;
                        [home.trim_end_matches('/').as_bytes(), b"/", rest].concat()
                    }
                    None => path.to_vec(),
                };
                Some(format!(
                    "file://{}",
                    String::from_utf8_lossy(&encode(&path))
                ))
            }
        }
    }
}

/// The view's link server: one loopback listener per remote session (machine and session), so
/// each session's files are their own origin (`http://127.0.0.1:<port>`) with their own token.
/// A page from a session then runs as it would opened locally (its scripts, sibling files,
/// `fetch()`, `localStorage`), and the browser keeps it out of other sessions' origins, whose
/// tokens it never sees. A session's listener starts the first time its links are made
/// ([`Links::target`]); it closes [`GRACE`] after its session left the snapshot ([`Links::keep`]),
/// or when [`MAX_ORIGINS`] others were used since, and with the view.
#[derive(Clone)]
pub struct Links {
    inner: Arc<LinksInner>,
}

struct LinksInner {
    how: How,
    slots: Mutex<Slots>,
    /// How many listeners were started (the tests count them).
    #[cfg(test)]
    listens: std::sync::atomic::AtomicUsize,
}

enum How {
    Serve {
        client: Client,
        rt: tokio::runtime::Handle,
    },
    /// Bases under one fixed prefix, nothing served (tests); a machine named `fail…` fails.
    #[cfg(test)]
    Fixed(String),
}

/// How long a session's listener outlives its session in the snapshot.
pub const GRACE: Duration = Duration::from_secs(600);
/// Most listeners open at once; the least recently used closes first.
pub const MAX_ORIGINS: usize = 128;
/// Wait after a listener failed to start, doubling to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// Where listeners' ports are picked, at random so a port rarely comes back for another session.
const PORTS: std::ops::RangeInclusive<u16> = 20000..=60000;
/// The soft open-files limit the view raises itself to ([`raise_open_files`]).
const OPEN_FILES: u64 = 8192;
/// Ports tried before giving up when they are all taken.
const PORT_TRIES: usize = 64;

#[derive(Default)]
struct Slots {
    map: HashMap<(String, String), Slot>,
    /// Bumped on every use, for least-recently-used order.
    tick: u64,
}

enum Slot {
    Live {
        base: String,
        /// [`Slots::tick`] when last used or seen in the snapshot.
        used: u64,
        /// When last used or seen in the snapshot.
        seen: Instant,
        /// Dropping it shuts the listener down.
        _stop: Option<oneshot::Sender<()>>,
    },
    /// The listener failed to start; not tried again before `retry_at`.
    Failed {
        retry_at: Instant,
        backoff: Duration,
    },
}

/// The view's link server, serving on the current runtime. Nothing listens until a session's
/// links are first made.
pub fn serve(client: Client) -> std::io::Result<Links> {
    let rt = tokio::runtime::Handle::try_current().map_err(std::io::Error::other)?;
    Ok(Links::with(How::Serve { client, rt }))
}

impl Links {
    fn with(how: How) -> Links {
        Links {
            inner: Arc::new(LinksInner {
                how,
                slots: Mutex::new(Slots::default()),
                #[cfg(test)]
                listens: Default::default(),
            }),
        }
    }

    /// Links whose bases are `<prefix>/<machine>/<session>`, with nothing behind them.
    #[cfg(test)]
    pub fn fixed(prefix: &str) -> Links {
        Links::with(How::Fixed(prefix.to_owned()))
    }

    /// Where a remote `session`'s files on `machine` link to, its relative paths joined to
    /// `cwd`; none when its listener could not start.
    pub fn target(&self, machine: &str, session: &str, cwd: &str) -> Option<Target> {
        Some(Target {
            base: Some(self.base(machine, session)?),
            cwd: cwd.to_owned(),
        })
    }

    /// The links' base for `session` (`-` for none) on `machine`,
    /// `http://127.0.0.1:<port>/<token>/<machine>/<session>`, starting its listener the first
    /// time. A link is the base and an absolute path (or `/~/…` for the machine's home).
    pub fn base(&self, machine: &str, session: &str) -> Option<String> {
        self.base_at(machine, session, Instant::now())
    }

    fn base_at(&self, machine: &str, session: &str, now: Instant) -> Option<String> {
        let key = (machine.to_owned(), session_seg(session).to_owned());
        let mut slots = self.inner.slots.lock().ok()?;
        slots.tick += 1;
        let tick = slots.tick;
        let backoff = match slots.map.get_mut(&key) {
            Some(Slot::Live {
                base, used, seen, ..
            }) => {
                (*used, *seen) = (tick, now);
                return Some(base.clone());
            }
            Some(Slot::Failed { retry_at, .. }) if now < *retry_at => return None,
            Some(Slot::Failed { backoff, .. }) => (*backoff * 2).min(RETRY_MAX),
            None => RETRY_FIRST,
        };
        match self.open(&key.0, &key.1) {
            Ok((base, stop)) => {
                slots.make_room(&key);
                let slot = Slot::Live {
                    base: base.clone(),
                    used: tick,
                    seen: now,
                    _stop: stop,
                };
                slots.map.insert(key, slot);
                Some(base)
            }
            Err(_) => {
                let retry_at = now + backoff;
                slots.map.insert(key, Slot::Failed { retry_at, backoff });
                None
            }
        }
    }

    /// The fleet's snapshot came: the listeners of its `sessions` (machine, session) and of its
    /// `machines` (their links outside a session) stay; any other closes once unseen for
    /// [`GRACE`], and a failed one is forgotten.
    pub fn keep<'a>(
        &self,
        sessions: impl IntoIterator<Item = (&'a str, &'a str)>,
        machines: impl IntoIterator<Item = &'a str>,
        now: Instant,
    ) {
        let live: HashSet<(&str, &str)> = sessions
            .into_iter()
            .map(|(m, s)| (m, session_seg(s)))
            .chain(machines.into_iter().map(|m| (m, "-")))
            .collect();
        let Ok(mut slots) = self.inner.slots.lock() else {
            return;
        };
        slots.tick += 1;
        let tick = slots.tick;
        slots.map.retain(|(m, s), slot| {
            let here = live.contains(&(m.as_str(), s.as_str()));
            match slot {
                Slot::Live { used, seen, .. } => {
                    if here {
                        (*used, *seen) = (tick, now);
                    }
                    now.saturating_duration_since(*seen) < GRACE
                }
                Slot::Failed { .. } => here,
            }
        });
    }

    /// Start a listener for `session` on `machine`: its links' base, and what stops it.
    fn open(
        &self,
        machine: &str,
        session: &str,
    ) -> std::io::Result<(String, Option<oneshot::Sender<()>>)> {
        #[cfg(test)]
        self.inner
            .listens
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match &self.inner.how {
            How::Serve { client, rt } => {
                let links = Arc::downgrade(&self.inner);
                let (base, stop) = listen(client.clone(), rt, links, machine, session)?;
                Ok((base, Some(stop)))
            }
            #[cfg(test)]
            How::Fixed(_) if machine.starts_with("fail") => Err(std::io::Error::other("test")),
            #[cfg(test)]
            How::Fixed(prefix) => Ok((format!("{prefix}/{}", path_base(machine, session)), None)),
        }
    }

    /// The bases of the listeners open now.
    #[cfg(test)]
    fn open_bases(&self) -> Vec<String> {
        let slots = self.inner.slots.lock().unwrap();
        let mut bases: Vec<String> = slots
            .map
            .values()
            .filter_map(|s| match s {
                Slot::Live { base, .. } => Some(base.clone()),
                Slot::Failed { .. } => None,
            })
            .collect();
        bases.sort();
        bases
    }
}

impl LinksInner {
    /// `session`'s listener on `machine` was just used: it is the most recently used, and seen.
    fn touch(&self, machine: &str, session: &str, now: Instant) {
        let Ok(mut slots) = self.slots.lock() else {
            return;
        };
        slots.tick += 1;
        let tick = slots.tick;
        let key = (machine.to_owned(), session_seg(session).to_owned());
        if let Some(Slot::Live { used, seen, .. }) = slots.map.get_mut(&key) {
            (*used, *seen) = (tick, now);
        }
    }
}

impl Slots {
    /// Close the least recently used listeners until one more fits under [`MAX_ORIGINS`].
    fn make_room(&mut self, for_key: &(String, String)) {
        loop {
            let live = self.map.iter().filter_map(|(k, s)| match s {
                Slot::Live { used, .. } if k != for_key => Some((k, *used)),
                _ => None,
            });
            let (count, oldest) = live.fold((0, None), |(n, old), (k, used)| {
                let old = match old {
                    Some((_, u)) if u <= used => old,
                    _ => Some((k, used)),
                };
                (n + 1, old)
            });
            match oldest {
                Some((k, _)) if count >= MAX_ORIGINS => {
                    let k = k.clone();
                    self.map.remove(&k);
                }
                _ => return,
            }
        }
    }
}

/// A session's path segment: `-` for none.
fn session_seg(session: &str) -> &str {
    if session.is_empty() {
        "-"
    } else {
        session
    }
}

/// `<machine>/<session>`, each percent-encoded.
fn path_base(machine: &str, session: &str) -> String {
    format!(
        "{}/{}",
        crate::cli::client::seg(machine),
        crate::cli::client::seg(session)
    )
}

/// Raise this process's soft limit on open files to [`OPEN_FILES`] (never past the hard limit,
/// never lowered; 4096 where the system takes no more): each session's listener holds a socket,
/// and the browser opens several connections to each.
pub fn raise_open_files() {
    // SAFETY: getrlimit/setrlimit only read and write the `rlimit` passed by reference.
    unsafe {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 {
            return;
        }
        // Never past the hard limit; past what the kernel takes (macOS's unlimited hard limit),
        // the smaller value.
        for want in [OPEN_FILES, 4096] {
            let want = (want as libc::rlim_t).min(lim.rlim_max);
            if lim.rlim_cur >= want {
                return;
            }
            let raised = libc::rlimit {
                rlim_cur: want,
                rlim_max: lim.rlim_max,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &raised) == 0 {
                return;
            }
        }
    }
}

/// A loopback listener on a port `pick` chooses, trying another while ports are taken (up to
/// `tries`). The socket doesn't reuse addresses, so a port another program listens on at
/// `127.0.0.1` or every IPv4 address is never taken over (one listening only on IPv6 can share
/// the number).
fn bind_loopback(
    rt: &tokio::runtime::Handle,
    mut pick: impl FnMut() -> u16,
    tries: usize,
) -> std::io::Result<tokio::net::TcpListener> {
    let _rt = rt.enter();
    let mut last = std::io::Error::from(std::io::ErrorKind::AddrInUse);
    for _ in 0..tries {
        let socket = tokio::net::TcpSocket::new_v4()?;
        match socket.bind(SocketAddr::from(([127, 0, 0, 1], pick()))) {
            Ok(()) => return socket.listen(1024),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// Start serving `session`'s files on `machine` on a new loopback port with a new token;
/// returns the links' base and what stops it. `?line=N` shows a text file with numbered lines,
/// at line N. Only requests under the token naming `127.0.0.1:<this port>` as their host, for
/// this machine and session, are answered, so other users, other sessions' pages, web pages and
/// names rebound to the loopback address can't read through it.
fn listen(
    client: Client,
    rt: &tokio::runtime::Handle,
    links: std::sync::Weak<LinksInner>,
    machine: &str,
    session: &str,
) -> std::io::Result<(String, oneshot::Sender<()>)> {
    let listener = bind_loopback(rt, || rand::rng().random_range(PORTS), PORT_TRIES)?;
    let port = listener.local_addr()?.port();
    let token = crate::util::random_hex(16);
    let app = Router::new()
        .route(
            &format!("/{token}/{{machine}}/{{session}}/{{*path}}"),
            get(fetch),
        )
        .with_state(Origin {
            client,
            token: token.clone(),
            port,
            machine: machine.to_owned(),
            session: session.to_owned(),
            cleared: Arc::new(AtomicBool::new(false)),
            links,
        });
    let (stop, stopped) = oneshot::channel::<()>();
    rt.spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await;
    });
    Ok((
        format!(
            "http://127.0.0.1:{port}/{token}/{}",
            path_base(machine, session)
        ),
        stop,
    ))
}

/// One session's listener.
#[derive(Clone)]
struct Origin {
    client: Client,
    token: String,
    port: u16,
    machine: String,
    /// The session, `-` for none.
    session: String,
    /// Whether the origin's storage was cleared yet ([`fetch`]).
    cleared: Arc<AtomicBool>,
    /// The link server it belongs to, told of each request it serves ([`LinksInner::touch`]).
    links: std::sync::Weak<LinksInner>,
}

async fn fetch(
    State(origin): State<Origin>,
    headers: HeaderMap,
    Path((machine, session, path)): Path<(String, String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    // A page served under another name (DNS rebinding) cannot read these.
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    if host != Some(&format!("127.0.0.1:{}", origin.port)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // No service worker: it would outlive the view and answer for whatever later gets this port.
    if headers.get("service-worker").is_some_and(|v| v == "script") {
        return StatusCode::FORBIDDEN.into_response();
    }
    // This port serves its own session's files only.
    if machine != origin.machine || session != origin.session {
        return StatusCode::NOT_FOUND.into_response();
    }
    // A page in use keeps its listener open.
    if let Some(links) = origin.links.upgrade() {
        links.touch(&machine, &session, Instant::now());
    }
    // The first page opened here clears what an earlier listener on this port (an earlier view
    // run, or a closed session's) left in the browser's storage for it. Cookies are per host,
    // not per port, so clearing them would hit every other service on 127.0.0.1.
    let clear = headers
        .get("sec-fetch-dest")
        .is_some_and(|v| v == "document")
        && !origin.cleared.swap(true, Ordering::Relaxed);
    let mut res = answer(&origin, &machine, &session, path, &query).await;
    if clear {
        res.headers_mut().insert(
            HeaderName::from_static("clear-site-data"),
            HeaderValue::from_static("\"storage\""),
        );
    }
    res
}

async fn answer(
    origin: &Origin,
    machine: &str,
    session: &str,
    path: String,
    query: &HashMap<String, String>,
) -> Response {
    // `~/…` is the machine's home; anything else is absolute.
    let path = if path.starts_with("~/") {
        path
    } else {
        format!("/{path}")
    };
    let line = query
        .get("line")
        .and_then(|l| l.parse::<u32>().ok())
        .filter(|n| *n > 0);
    let sid = Some(session).filter(|s| *s != "-");
    match origin.client.file(machine, &path, sid).await {
        // Found elsewhere (a name the session wrote in another folder): shown from where it is,
        // so a page's relative links resolve there.
        Ok((_, Some(at))) if at != path && at.starts_with('/') => {
            let mut to = format!(
                "/{}/{}{}",
                origin.token,
                path_base(machine, session),
                String::from_utf8_lossy(&encode(at.as_bytes()))
            );
            if let Some(n) = line {
                to.push_str(&format!("?line={n}"));
            }
            match HeaderValue::from_str(&to) {
                Ok(v) => (
                    StatusCode::TEMPORARY_REDIRECT,
                    file_headers("text/plain; charset=utf-8"),
                    [(header::LOCATION, v)],
                )
                    .into_response(),
                Err(_) => StatusCode::NOT_FOUND.into_response(),
            }
        }
        Ok((bytes, _)) => {
            let ct = content_type(&path, &bytes);
            match line {
                // Source at a line (`notes.md:12`, `app.js:40`): numbered lines.
                Some(n) if is_source(ct) && std::str::from_utf8(&bytes).is_ok() => (
                    numbered_headers(),
                    numbered(&path, &String::from_utf8_lossy(&bytes), n),
                )
                    .into_response(),
                _ => (file_headers(ct), bytes).into_response(),
            }
        }
        Err(e) => (
            StatusCode::NOT_FOUND,
            file_headers("text/plain; charset=utf-8"),
            format!("{path} on {machine}: {e:#}"),
        )
            .into_response(),
    }
}

/// Headers for a file from a session. Its session's port is its own origin, so a page runs as
/// it would from disk (no sandbox: its scripts run and read its sibling files). `nosniff` keeps
/// text from being taken for HTML or a script, `Cross-Origin-Resource-Policy: same-origin` keeps
/// another origin (another session's page) from loading it as a script, image or style, no
/// referrer leaves with a link a page follows (the URL holds the token), and nothing is cached.
fn file_headers(content_type: &'static str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    h
}

/// Headers for pooltime's own page of numbered lines ([`numbered`]): it has no scripts and
/// loads nothing, and its policy keeps it so.
fn numbered_headers() -> HeaderMap {
    let mut h = file_headers("text/html; charset=utf-8");
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    h
}

/// A text file as a page of numbered lines, each with an anchor (`#L12`) and the one at `line`
/// marked, so a link to `notes.md:12` opens at line 12.
fn numbered(path: &str, text: &str, line: u32) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut page = format!(
        "<!doctype html><meta charset=utf-8><title>{}:{line}</title><style>\
         body{{margin:0;font:13px/1.45 ui-monospace,Menlo,monospace}}\
         table{{border-collapse:collapse;width:100%}}\
         td{{padding:0 .8em;vertical-align:top;white-space:pre-wrap}}\
         td:first-child{{width:1%;color:#888;text-align:right;user-select:none}}\
         tr:target,tr.at{{background:#fff3b0}}\
         @media(prefers-color-scheme:dark){{body{{background:#1e1e1e;color:#ddd}}\
         tr:target,tr.at{{background:#4a4520}}}}</style><table>",
        html_escape(name)
    );
    for (i, l) in text.lines().enumerate() {
        let n = i + 1;
        let at = if n == line as usize { " class=at" } else { "" };
        page.push_str(&format!(
            "<tr id=L{n}{at}><td>{n}</td><td>{}</td></tr>",
            html_escape(l)
        ));
    }
    page.push_str("</table>");
    page
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

fn content_type(path: &str, bytes: &[u8]) -> &'static str {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("xml") => "application/xml",
        Some("wasm") => "application/wasm",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga") => "audio/ogg",
        Some("m4a") => "audio/mp4",
        Some("flac") => "audio/flac",
        Some("glb") => "model/gltf-binary",
        Some("gltf") => "model/gltf+json",
        _ if std::str::from_utf8(bytes).is_ok() => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Whether a file of type `ct` is source a `:LINE` link shows as numbered lines.
fn is_source(ct: &str) -> bool {
    matches!(
        ct,
        "text/plain; charset=utf-8"
            | "text/css; charset=utf-8"
            | "text/javascript; charset=utf-8"
            | "application/json"
            | "application/xml"
            | "application/manifest+json"
            | "model/gltf+json"
    )
}

/// A session's output on its way to the terminal, its file references pointed at a [`Target`]:
/// `file://` hyperlinks and hyperlinks to relative or absolute paths are pointed at it, and file
/// paths in the text become hyperlinks to it. Escape sequences other than those links, and the
/// text of existing links, stay as they are. Whether a link is open carries over from one read
/// to the next, and so does whether the last read ended between words; a caller holds back an
/// unfinished escape sequence and the word at the end of a read ([`tail_len`]), so neither is
/// cut in two.
pub struct Rewrite {
    target: Target,
    in_link: bool,
    /// The last read ended where a word may start (a space, an escape sequence, nothing yet).
    word_start: bool,
}

impl Rewrite {
    pub fn new(target: Target) -> Rewrite {
        Rewrite {
            target,
            in_link: false,
            word_start: true,
        }
    }

    pub fn apply(&mut self, out: &[u8]) -> Vec<u8> {
        if out.is_empty() {
            return Vec::new();
        }
        let mut res = Vec::with_capacity(out.len());
        // Just past an escape sequence (a colour change or a cursor move before a path, say),
        // or where the last read left off between words.
        let mut after_escape = self.word_start;
        let mut i = 0;
        while i < out.len() {
            if out[i] == 0x1b {
                let end = escape_end(out, i);
                let seq = &out[i..end];
                match osc8_uri(seq) {
                    Some(uri) => {
                        self.in_link = !uri.is_empty();
                        let url = link_path(uri, &self.target.cwd)
                            .and_then(|(path, line)| self.target.url(&path, line));
                        match url {
                            Some(url) => {
                                let t = terminator_len(seq);
                                res.extend_from_slice(&seq[..seq.len() - uri.len() - t]);
                                res.extend_from_slice(url.as_bytes());
                                res.extend_from_slice(&seq[seq.len() - t..]);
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
            if !self.in_link && starts_ref(out, i, after_escape) {
                let found = file_ref(&out[i..], &self.target.cwd)
                    .and_then(|f| Some((self.target.url(&f.path, f.line)?, f.len)));
                if let Some((url, len)) = found {
                    res.extend_from_slice(b"\x1b]8;;");
                    res.extend_from_slice(url.as_bytes());
                    res.extend_from_slice(ST);
                    res.extend_from_slice(&out[i..i + len]);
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
        self.word_start = after_escape || out.last().is_some_and(|&b| before_word(b));
        res
    }
}

/// The file references in `text` (plain, no escapes) as (byte offset, length, link), for the
/// view's own panes.
pub fn refs(text: &str, target: &Target) -> Vec<(usize, usize, String)> {
    let b = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if starts_ref(b, i, i == 0) {
            if let Some(f) = file_ref(&b[i..], &target.cwd) {
                let shown = text.get(i..i + f.len).unwrap_or("");
                if !shown.is_empty() && !shown.chars().any(char::is_control) {
                    if let Some(url) = target.url(&f.path, f.line) {
                        found.push((i, f.len, url));
                        i += f.len;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    found
}

/// Length of the word at the end of `out` that a reference could still be growing into (the
/// next read may finish `/Users/me/no` as `/Users/me/notes.md`): from the last space, quote,
/// bracket or escape sequence to the end. 0 when there is none, it has no `/` or `.` yet (so
/// typed text isn't held back; a name cut before its dot then is not linked, see
/// [`Rewrite`]), or it is too long to hold back.
pub fn tail_len(out: &[u8]) -> usize {
    let mut start = 0;
    let mut i = 0;
    while i < out.len() {
        if out[i] == 0x1b {
            i = escape_end(out, i);
            start = i;
            continue;
        }
        if is_stop(out[i]) {
            start = i + 1;
        }
        i += 1;
    }
    let word = &out[start..];
    if word.len() > TAIL_MAX || !word.iter().any(|&b| b == b'/' || b == b'.') {
        return 0;
    }
    word.len()
}

/// End (exclusive) of the escape sequence at `i`, as the relay judges it
/// ([`super::escapes::seq_end`]); an unfinished sequence runs to the end of `out`.
fn escape_end(out: &[u8], i: usize) -> usize {
    super::escapes::seq_end(out, i).unwrap_or(out.len())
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

/// The file a hyperlink's URI names, decoded, and its line (`#L12`): a `file://` URI, an
/// absolute or `~/…` path, or a path relative to `cwd` (Claude Code links a markdown link to
/// `docs/x.md` so). None for any other scheme.
fn link_path(uri: &[u8], cwd: &str) -> Option<(Vec<u8>, Option<u32>)> {
    let cut = uri
        .iter()
        .position(|&b| b == b'#' || b == b'?')
        .unwrap_or(uri.len());
    let line = uri
        .get(cut..)
        .and_then(|f| f.strip_prefix(b"#L"))
        .and_then(|n| std::str::from_utf8(n).ok()?.parse().ok());
    let (body, line) = (&uri[..cut], line);
    let path = if let Some(rest) = body.strip_prefix(b"file://") {
        decode(&rest[rest.iter().position(|&b| b == b'/')?..])?
    } else if has_scheme(body) || body.starts_with(b"//") || body.is_empty() {
        return None;
    } else if body.starts_with(b"/") || body.starts_with(b"~/") {
        decode(body)?
    } else if cwd.starts_with('/') {
        [cwd.as_bytes(), b"/", &decode(body)?].concat()
    } else {
        return None;
    };
    Some((normalize(&path), line))
}

/// Whether `uri` starts with a scheme (`https:`, `mailto:`).
fn has_scheme(uri: &[u8]) -> bool {
    match uri.iter().position(|&b| b == b':') {
        Some(c) => {
            c > 0
                && uri[0].is_ascii_alphabetic()
                && uri[..c]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        }
        None => false,
    }
}

fn decode(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' {
            let hex = std::str::from_utf8(s.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    Some(out)
}

/// `path` with `.` and `..` worked out (never above `/` or `~`) and doubled slashes dropped.
fn normalize(path: &[u8]) -> Vec<u8> {
    let (root, rest): (&[u8], &[u8]) = match path.strip_prefix(b"~/") {
        Some(rest) => (b"~", rest),
        None => (b"", path),
    };
    let mut parts: Vec<&[u8]> = Vec::new();
    for part in rest.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let mut out = root.to_vec();
    for p in parts {
        out.push(b'/');
        out.extend_from_slice(p);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    out
}

/// Bytes a file reference in text never holds: whitespace, quotes, brackets and controls.
fn is_stop(b: u8) -> bool {
    b <= b' '
        || matches!(
            b,
            b'"' | b'\'' | b'`' | b'<' | b'>' | b'(' | b')' | b'[' | b']' | 0x7f
        )
}

/// Whether a word may start right after `b`.
fn before_word(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'\t' | b'(' | b'[' | b'`' | b'"' | b'\'' | b'\n' | b'\r' | b':' | b'='
    )
}

/// Whether a reference may start at `i`: at a word's start (`word_start`: `i` is just past an
/// escape sequence, or at the start of text that begins between words), looking like a path.
fn starts_ref(out: &[u8], i: usize, word_start: bool) -> bool {
    let before_ok = word_start || (i > 0 && before_word(out[i - 1]));
    let s = &out[i..];
    before_ok
        && (PATH_STARTS.iter().any(|p| s.starts_with(p.as_bytes()))
            || s.starts_with(b"~/")
            || s[0].is_ascii_alphanumeric()
            || matches!(s[0], b'.' | b'_'))
}

/// A file reference found in text.
#[derive(Debug, PartialEq)]
struct Found {
    /// Its length in the text, `:LINE` included.
    len: usize,
    /// The file: absolute, or `~/…`.
    path: Vec<u8>,
    line: Option<u32>,
}

/// The file reference at the start of `s`: up to a space, quote, bracket or escape, minus
/// trailing punctuation, with an optional `:LINE`, `:LINE:COL` or `:LINE-LINE`. An absolute
/// (under [`PATH_STARTS`]) or `~/…` path needs a short extension; a relative one, joined to
/// `cwd`, one of [`NAMED_EXTS`], and no scheme or `:` in it.
fn file_ref(s: &[u8], cwd: &str) -> Option<Found> {
    let end = s.iter().position(|&b| is_stop(b)).unwrap_or(s.len());
    let token = &s[..end];
    if token.windows(3).any(|w| w == b"://") {
        return None;
    }
    let mut len = end;
    while len > 0 && matches!(s[len - 1], b'.' | b',' | b':' | b';' | b'!' | b'?') {
        len -= 1;
    }
    let (plen, line) = line_suffix(&s[..len]);
    let p = &s[..plen];
    let absolute = p.starts_with(b"/") || p.starts_with(b"~/");
    if absolute && p.starts_with(b"/") && !PATH_STARTS.iter().any(|x| p.starts_with(x.as_bytes())) {
        return None;
    }
    let name = &p[p.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1)..];
    let dot = name.iter().rposition(|&b| b == b'.')?;
    let ext = &name[dot + 1..];
    let ext_ok = dot > 0
        && (1..=8).contains(&ext.len())
        && ext.iter().all(u8::is_ascii_alphanumeric)
        && (absolute
            || NAMED_EXTS
                .iter()
                .any(|e| e.as_bytes().eq_ignore_ascii_case(ext)));
    if !ext_ok {
        return None;
    }
    let path = if absolute {
        p.to_vec()
    } else {
        if !cwd.starts_with('/') || p.contains(&b':') || p.contains(&b'%') {
            return None;
        }
        [cwd.as_bytes(), b"/", p].concat()
    };
    Some(Found {
        len,
        path: normalize(&path),
        line,
    })
}

/// Where `t`'s `:LINE` (`:12`, `:12:5`, `:12-20`) starts in its last part, and the line.
fn line_suffix(t: &[u8]) -> (usize, Option<u32>) {
    let name_at = t.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    let Some(colon) = t[name_at..].iter().position(|&b| b == b':') else {
        return (t.len(), None);
    };
    let colon = name_at + colon;
    let rest = &t[colon + 1..];
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let tail = &rest[digits..];
    let tail_ok = tail.is_empty()
        || (matches!(tail[0], b':' | b'-')
            && tail.len() > 1
            && tail[1..].iter().all(u8::is_ascii_digit));
    match std::str::from_utf8(&rest[..digits])
        .ok()
        .and_then(|n| n.parse().ok())
    {
        Some(n) if tail_ok && (1..=7).contains(&digits) => (colon, Some(n)),
        _ => (t.len(), None),
    }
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

    const BASE: &str = "http://127.0.0.1:9/t/mini/s-1";

    fn target() -> Target {
        Target {
            base: Some(BASE.into()),
            cwd: "/Users/me/app".into(),
        }
    }

    fn rw(s: &str) -> String {
        String::from_utf8(Rewrite::new(target()).apply(s.as_bytes())).unwrap()
    }

    fn link(uri: &str, text: &str) -> String {
        format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\")
    }

    fn at(path: &str) -> String {
        format!("{BASE}{path}")
    }

    #[test]
    fn a_links_base_names_the_machine_and_the_session() {
        let l = Links::fixed("http://127.0.0.1:9/t");
        assert_eq!(
            l.base("mini 1", "s-1").unwrap(),
            "http://127.0.0.1:9/t/mini%201/s-1"
        );
        assert_eq!(l.base("mini", "").unwrap(), "http://127.0.0.1:9/t/mini/-");
        assert_eq!(
            l.target("mini", "s-1", "/w"),
            Some(Target {
                base: Some("http://127.0.0.1:9/t/mini/s-1".into()),
                cwd: "/w".into()
            })
        );
    }

    /// A page's relative URLs (its scripts, styles, `fetch()`es) resolve beside it, under its
    /// session's base, as they would opened from disk.
    #[test]
    fn a_pages_relative_urls_stay_under_its_sessions_base() {
        let l = Links::fixed("http://127.0.0.1:9/t");
        let t = l.target("mini", "s-1", "/w").unwrap();
        let page = reqwest::Url::parse(&t.url(b"/Users/me/app/mock.html", None).unwrap()).unwrap();
        for (rel, path) in [
            ("app.js", "/Users/me/app/app.js"),
            ("./data/x.json", "/Users/me/app/data/x.json"),
            ("../style.css", "/Users/me/style.css"),
            ("img/a%20b.png", "/Users/me/app/img/a%20b.png"),
        ] {
            assert_eq!(
                page.join(rel).unwrap().as_str(),
                format!("http://127.0.0.1:9/t/mini/s-1{path}"),
                "{rel}"
            );
        }
    }

    #[test]
    fn file_hyperlinks_point_at_the_view() {
        assert_eq!(
            rw(&link("file:///Users/me/app/shot%201.png", "shot")),
            link(&at("/Users/me/app/shot%201.png"), "shot")
        );
        assert_eq!(
            rw("\x1b]8;id=1;file://mini.lan/tmp/a.html\x07x\x1b]8;;\x07"),
            format!("\x1b]8;id=1;{}\x07x\x1b]8;;\x07", at("/tmp/a.html"))
        );
        let web = link("https://example.com/Users/x.png", "/Users/me/a.png");
        assert_eq!(rw(&web), web, "other links and their text are kept");
        for other in [
            "mailto:me@example.com",
            "#top",
            "//cdn.example.com/x.js",
            "",
        ] {
            let l = link(other, "x");
            assert_eq!(rw(&l), l, "{other:?}");
        }
    }

    /// Claude Code links a markdown link's target as written: `[summary](docs/summary.md)`.
    #[test]
    fn hyperlinks_to_relative_paths_are_joined_to_the_sessions_folder() {
        assert_eq!(
            rw("\x1b]8;id=7;docs/summary.md\x07summary\x1b]8;;\x07"),
            format!(
                "\x1b]8;id=7;{}\x07summary\x1b]8;;\x07",
                at("/Users/me/app/docs/summary.md")
            )
        );
        assert_eq!(
            rw(&link("../other/a%20b.md#L3", "a")),
            link(&at("/Users/me/other/a%20b.md?line=3#L3"), "a")
        );
        assert_eq!(
            rw(&link("~/notes/x.md", "x")),
            link(&at("/~/notes/x.md"), "x")
        );
        let none = Target {
            base: Some(BASE.into()),
            cwd: String::new(),
        };
        let l = link("docs/summary.md", "s");
        assert_eq!(
            String::from_utf8(Rewrite::new(none).apply(l.as_bytes())).unwrap(),
            l,
            "without a folder a relative link is left alone"
        );
    }

    #[test]
    fn bare_file_paths_become_links() {
        assert_eq!(
            rw("saved to /Users/me/app/build/mock.png."),
            format!(
                "saved to {}.",
                link(
                    &at("/Users/me/app/build/mock.png"),
                    "/Users/me/app/build/mock.png"
                )
            )
        );
        assert_eq!(
            rw("see /tmp/a b.xyz"),
            "see /tmp/a b.xyz",
            "a path without an extension before the space is left alone"
        );
        assert_eq!(
            rw("dir /Users/me/app/ and a/Users/x.xyz"),
            "dir /Users/me/app/ and a/Users/x.xyz"
        );
        assert_eq!(
            rw("at /etc/hosts.txt and ~/x/n.md"),
            format!(
                "at /etc/hosts.txt and {}",
                link(&at("/~/x/n.md"), "~/x/n.md")
            ),
            "only usual absolute starts; `~/` is the machine's home"
        );
    }

    #[test]
    fn relative_file_names_join_the_sessions_folder_with_their_line() {
        // As Claude Code draws them: words placed with cursor moves, a name after `(`.
        assert_eq!(
            rw("\x1b[1mWrite\x1b[22m(profile-compare.html)"),
            format!(
                "\x1b[1mWrite\x1b[22m({})",
                link(
                    &at("/Users/me/app/profile-compare.html"),
                    "profile-compare.html"
                )
            )
        );
        assert_eq!(
            rw("to\x1b[24G\x1b[1mdocs/summary.md\x1b[89G"),
            format!(
                "to\x1b[24G\x1b[1m{}\x1b[89G",
                link(&at("/Users/me/app/docs/summary.md"), "docs/summary.md")
            )
        );
        assert_eq!(
            rw("see docs/notes.md:2, then ./a/../src/app.rs:10:4."),
            format!(
                "see {}, then {}.",
                link(
                    &at("/Users/me/app/docs/notes.md?line=2#L2"),
                    "docs/notes.md:2"
                ),
                link(
                    &at("/Users/me/app/src/app.rs?line=10#L10"),
                    "./a/../src/app.rs:10:4"
                )
            )
        );
        for prose in [
            "e.g. this",
            "see example.com today",
            "version v1.16.1",
            "user@example.com",
            "https://example.com/a.html",
            "a.b.q",
            ".env",
            "scp host:notes.txt",
            "word.md.",
        ] {
            let out = rw(prose);
            if prose == "word.md." || prose == "scp host:notes.txt" {
                assert!(out.contains("\x1b]8;;"), "{prose:?}: {out:?}");
            } else {
                assert_eq!(out, prose, "{prose:?}");
            }
        }
        assert_eq!(
            rw("mid-word x/y.md"),
            format!("mid-word {}", link(&at("/Users/me/app/x/y.md"), "x/y.md"))
        );
    }

    #[test]
    fn escape_sequences_are_never_touched() {
        let s = "\x1b[38;5;2m/Users/me/x.png\x1b[0m \x1b]0;/Users/me/t.txt notes.md\x07";
        let out = rw(s);
        assert!(out.starts_with(&format!("\x1b[38;5;2m\x1b]8;;{}", at("/Users/me/x.png"))));
        assert!(
            out.ends_with("\x1b[0m \x1b]0;/Users/me/t.txt notes.md\x07"),
            "{out:?}"
        );
    }

    #[test]
    fn escape_sequences_end_where_the_relay_says() {
        // A charset choice (nF) is three bytes, so the path after it starts a word.
        assert_eq!(
            rw("\x1b(B/tmp/x.png"),
            format!("\x1b(B{}", link(&at("/tmp/x.png"), "/tmp/x.png"))
        );
        // BEL ends an OSC only: a DCS runs on to its ST, path and all.
        let dcs = "\x1bPq\x07 /tmp/x.png\x1b\\";
        assert_eq!(rw(dcs), dcs);
    }

    #[test]
    fn text_inside_a_link_stays_plain_across_reads() {
        let mut r = Rewrite::new(target());
        let a = r.apply(b"\x1b]8;;https://example.com\x1b\\see ");
        let b = r.apply(b"notes.md\x1b]8;;\x1b\\ then notes.md");
        let (a, b) = (String::from_utf8(a).unwrap(), String::from_utf8(b).unwrap());
        assert_eq!(a, "\x1b]8;;https://example.com\x1b\\see ");
        assert_eq!(
            b,
            format!(
                "notes.md\x1b]8;;\x1b\\ then {}",
                link(&at("/Users/me/app/notes.md"), "notes.md")
            )
        );
    }

    /// A read can end anywhere; what is held back ([`tail_len`]) and put in front of the next
    /// read gives the same output as one read, for every split, except a word cut before its
    /// first `/` or `.` (not held back): that reference stays plain text, never a wrong link.
    #[test]
    fn a_reference_or_sequence_split_between_reads_is_rewritten_whole() {
        let whole = "\x1b[1mWrote\x1b[22m to /Users/me/app/out/compare.html and \
                     \x1b]8;id=3;docs/x.md\x07x\x1b]8;;\x07 (docs/notes.md:12)\r\n";
        let one = rw(whole);
        assert!(one.contains(&at("/Users/me/app/out/compare.html")));
        assert!(one.contains(&at("/Users/me/app/docs/x.md")));
        assert!(one.contains(&at("/Users/me/app/docs/notes.md?line=12#L12")));
        let b = whole.as_bytes();
        for cut in 0..=b.len() {
            let mut r = Rewrite::new(target());
            let mut shown = Vec::new();
            let mut carry = Vec::new();
            for part in [&b[..cut], &b[cut..]] {
                let mut buf = std::mem::take(&mut carry);
                buf.extend_from_slice(part);
                // The relay holds back an unfinished escape sequence, else the last word.
                let keep = match buf.len() - super::super::escapes::whole_len(&buf) {
                    0 => tail_len(&buf),
                    n => n,
                };
                carry = buf.split_off(buf.len() - keep);
                shown.extend(r.apply(&buf));
            }
            shown.extend(r.apply(&carry));
            let shown = String::from_utf8(shown).unwrap();
            let cut_word = |w: &str| {
                let at = whole.find(w).unwrap();
                let sep = at + w.find(['/', '.']).unwrap();
                (at + 1..=sep).contains(&cut)
            };
            if ["docs/notes.md", "compare.html", "/Users/me"]
                .iter()
                .any(|w| cut_word(w))
                && shown != one
            {
                assert_eq!(plain(&shown), plain(&one), "cut at {cut}");
                for url in urls(&shown) {
                    assert!(urls(&one).contains(&url), "cut at {cut}: {url}");
                }
            } else {
                assert_eq!(shown, one, "cut at {cut}");
            }
        }
    }

    /// `s` without its OSC 8 sequences.
    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(at) = rest.find("\x1b]8;") {
            out.push_str(&rest[..at]);
            let after = &rest[at..];
            let end = [
                after.find('\x07').map(|e| e + 1),
                after.find("\x1b\\").map(|e| e + 2),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap();
            rest = &after[end..];
        }
        out.push_str(rest);
        out
    }

    fn urls(s: &str) -> Vec<String> {
        s.split("\x1b]8;")
            .skip(1)
            .filter_map(|p| {
                let p = &p[p.find(';')? + 1..];
                let end = p.find(['\x07', '\x1b'])?;
                Some(p[..end].to_owned()).filter(|u| !u.is_empty())
            })
            .collect()
    }

    #[test]
    fn a_word_cut_before_a_read_ends_starts_no_reference() {
        let mut r = Rewrite::new(target());
        let a = String::from_utf8(r.apply(b"see profile-comp")).unwrap();
        let b = String::from_utf8(r.apply(b"are.html, then ")).unwrap();
        let c = String::from_utf8(r.apply(b"notes.md")).unwrap();
        assert_eq!(a, "see profile-comp");
        assert_eq!(b, "are.html, then ", "no link to a wrong `are.html`");
        assert_eq!(c, link(&at("/Users/me/app/notes.md"), "notes.md"));
    }

    #[test]
    fn the_tail_held_back_is_the_last_word_only() {
        assert_eq!(tail_len(b"see /Users/me/no"), "/Users/me/no".len());
        assert_eq!(tail_len(b"done\r\n"), 0);
        assert_eq!(tail_len(b"x\x1b[1m"), 0, "never part of an escape sequence");
        assert_eq!(tail_len(b"\x1b[1ma.b"), 3);
        assert_eq!(tail_len(b"\x1b(Ba.b"), 3, "an nF escape is whole");
        assert_eq!(tail_len(b"typing a word"), 0, "nothing like a path yet");
        assert_eq!(tail_len(&[b'/'; TAIL_MAX + 1]), 0, "too long to hold");
    }

    #[test]
    fn the_peek_box_finds_references_in_plain_text() {
        let t = target();
        let text = "wrote profile-compare.html and /tmp/x.png";
        let r = refs(text, &t);
        assert_eq!(
            r,
            vec![
                (6, 20, at("/Users/me/app/profile-compare.html")),
                (31, 10, at("/tmp/x.png")),
            ]
        );
        let local = Target::local("/Users/me/app");
        assert_eq!(refs("see docs/a b.xyz", &local), vec![]);
        assert_eq!(
            refs("see docs/a%b.md and x.md", &local),
            vec![(20, 4, "file:///Users/me/app/x.md".into())],
            "a local session's links are file:// ones"
        );
    }

    /// A session's files run as they would from disk (its port is its own origin), never
    /// sniffed, loaded by no other origin, and sending no referrer; pooltime's own numbered page
    /// runs nothing.
    #[test]
    fn served_files_run_in_their_origin_never_sniffed_and_send_no_referrer() {
        for ct in [
            "text/html; charset=utf-8",
            "image/svg+xml",
            "text/javascript; charset=utf-8",
            "text/plain; charset=utf-8",
            "application/pdf",
        ] {
            let h = file_headers(ct);
            assert_eq!(h[header::CONTENT_TYPE], ct);
            assert!(h.get(header::CONTENT_SECURITY_POLICY).is_none(), "{ct}");
            assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(h[header::CACHE_CONTROL], "no-store");
            assert_eq!(h["cross-origin-resource-policy"], "same-origin");
        }
        let page = numbered_headers();
        assert_eq!(page[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(
            page[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; style-src 'unsafe-inline'; sandbox"
        );
        assert_eq!(page[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn a_text_file_with_a_line_is_a_page_of_numbered_lines() {
        let page = numbered("/a/notes.md", "one\n<two> & \"x\"\nthree", 2);
        assert!(page.contains("<title>notes.md:2</title>"), "{page}");
        assert!(page.contains("<tr id=L1><td>1</td><td>one</td></tr>"));
        assert!(page.contains(
            "<tr id=L2 class=at><td>2</td><td>&lt;two&gt; &amp; &quot;x&quot;</td></tr>"
        ));
        assert!(!page.contains("<script"));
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
        // What a web page loads gets the type a browser needs to use it.
        for (name, ct) in [
            ("app.wasm", "application/wasm"),
            ("a.mjs", "text/javascript; charset=utf-8"),
            ("a.cjs", "text/javascript; charset=utf-8"),
            ("a.js.map", "application/json"),
            ("s.css", "text/css; charset=utf-8"),
            ("f.woff", "font/woff"),
            ("f.woff2", "font/woff2"),
            ("f.ttf", "font/ttf"),
            ("favicon.ico", "image/x-icon"),
            ("i.avif", "image/avif"),
            ("feed.xml", "application/xml"),
            ("site.webmanifest", "application/manifest+json"),
            ("s.mp3", "audio/mpeg"),
            ("s.wav", "audio/wav"),
            ("s.ogg", "audio/ogg"),
            ("v.webm", "video/webm"),
            ("m.glb", "model/gltf-binary"),
        ] {
            assert_eq!(content_type(name, &[0xff]), ct, "{name}");
        }
        assert!(is_source(content_type("a.js", b"x")));
        assert!(is_source(content_type("a.xml", b"x")));
        assert!(!is_source(content_type("a.html", b"x")));
        assert!(!is_source(content_type("a.svg", b"x")));
    }

    /// A session's listener stays while its session is in the snapshot, and closes [`GRACE`]
    /// after it left; a machine's links outside a session stay while the machine is listed.
    #[test]
    fn a_listener_closes_a_grace_period_after_its_session_left() {
        let l = Links::fixed("http://127.0.0.1:9/t");
        let t0 = Instant::now();
        l.base_at("mini", "s-1", t0).unwrap();
        l.base_at("mini", "s-2", t0).unwrap();
        l.base_at("mini", "", t0).unwrap();
        let min = Duration::from_secs(60);
        l.keep([("mini", "s-1")], ["mini"], t0 + GRACE - min);
        assert_eq!(l.open_bases().len(), 3, "within the grace period");
        l.keep([("mini", "s-1")], ["mini"], t0 + GRACE);
        assert_eq!(
            l.open_bases(),
            [
                "http://127.0.0.1:9/t/mini/-",
                "http://127.0.0.1:9/t/mini/s-1"
            ],
            "s-2 left the snapshot a grace period ago"
        );
        l.keep([], [], t0 + GRACE * 2 - min);
        assert_eq!(l.open_bases().len(), 2, "last seen at t0 + GRACE");
        l.keep([], [], t0 + GRACE * 2);
        assert!(l.open_bases().is_empty());
        let made = l.inner.listens.load(std::sync::atomic::Ordering::Relaxed);
        l.base_at("mini", "s-1", t0 + GRACE * 2).unwrap();
        assert_eq!(
            l.inner.listens.load(std::sync::atomic::Ordering::Relaxed),
            made + 1,
            "a closed one starts again when its links are made"
        );
    }

    /// At most [`MAX_ORIGINS`] listeners: the least recently used closes first.
    #[test]
    fn listeners_past_the_cap_close_least_recently_used_first() {
        let l = Links::fixed("http://127.0.0.1:9/t");
        let t0 = Instant::now();
        for i in 0..MAX_ORIGINS {
            l.base_at("mini", &format!("s-{i}"), t0).unwrap();
        }
        l.base_at("mini", "s-0", t0).unwrap();
        assert_eq!(l.open_bases().len(), MAX_ORIGINS);
        l.base_at("mini", "new", t0).unwrap();
        let open = l.open_bases();
        assert_eq!(open.len(), MAX_ORIGINS);
        assert!(
            open.contains(&"http://127.0.0.1:9/t/mini/s-0".to_owned()),
            "used lately"
        );
        assert!(
            !open.contains(&"http://127.0.0.1:9/t/mini/s-1".to_owned()),
            "the oldest"
        );
        assert!(open.contains(&"http://127.0.0.1:9/t/mini/new".to_owned()));
    }

    /// A listener that fails to start is not tried again on every frame: it waits, doubling.
    #[test]
    fn a_failed_listener_is_retried_after_a_growing_wait() {
        let l = Links::fixed("http://127.0.0.1:9/t");
        let tries = || l.inner.listens.load(std::sync::atomic::Ordering::Relaxed);
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(l.base_at("fail-1", "s", t0), None);
        assert_eq!(l.target("fail-1", "s", "/w"), None);
        assert_eq!(tries(), 1);
        assert_eq!(l.base_at("fail-1", "s", t0 + ms(999)), None);
        assert_eq!(tries(), 1, "waiting");
        assert_eq!(l.base_at("fail-1", "s", t0 + ms(1000)), None);
        assert_eq!(tries(), 2, "after a second");
        assert_eq!(l.base_at("fail-1", "s", t0 + ms(2999)), None);
        assert_eq!(tries(), 2, "now two seconds");
        assert_eq!(l.base_at("fail-1", "s", t0 + ms(3000)), None);
        assert_eq!(tries(), 3);
        // A failed one is forgotten once its session is gone.
        l.keep([], [], t0 + ms(3000));
        assert_eq!(l.base_at("fail-1", "s", t0 + ms(3001)), None);
        assert_eq!(tries(), 4, "tried afresh");
    }

    /// A port taken (by anything, on any address) is skipped for the next pick; ports come from
    /// [`PORTS`].
    #[tokio::test]
    async fn a_listener_takes_a_free_port_and_never_a_taken_one() {
        let rt = tokio::runtime::Handle::current();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let free_port = free.local_addr().unwrap().port();
        drop(free);
        let mut picks = vec![free_port, taken.local_addr().unwrap().port()];
        // A port held on every address. Only on Linux: on macOS a listener on a non-loopback
        // address can raise the firewall's "accept incoming connections?" dialog.
        #[cfg(target_os = "linux")]
        let _wild = {
            let wild = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
            picks.insert(1, wild.local_addr().unwrap().port());
            wild
        };
        let tries = picks.len();
        let l = bind_loopback(&rt, || picks.pop().unwrap(), tries).unwrap();
        assert_eq!(l.local_addr().unwrap().port(), free_port);
        let busy = taken.local_addr().unwrap().port();
        let e = bind_loopback(&rt, || busy, 2).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AddrInUse);
        for _ in 0..20 {
            let p = rand::rng().random_range(PORTS);
            assert!((20000..=60000).contains(&p));
        }
    }

    #[test]
    fn the_open_files_limit_is_raised() {
        let get = || {
            let mut lim = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: reads into the rlimit passed.
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) }, 0);
            lim
        };
        let before = get();
        raise_open_files();
        let lim = get();
        assert!(lim.rlim_cur >= (4096 as libc::rlim_t).min(lim.rlim_max));
        assert!(lim.rlim_cur <= before.rlim_cur.max(OPEN_FILES as libc::rlim_t));
        assert!(lim.rlim_cur <= lim.rlim_max);
        assert_eq!(
            lim.rlim_max, before.rlim_max,
            "the hard limit is left alone"
        );
    }

    /// A request a listener serves keeps it open: it counts as used and seen.
    #[test]
    fn a_served_request_keeps_its_listener() {
        let l = Links::fixed("http://127.0.0.1:9/t");
        let t0 = Instant::now();
        for i in 0..MAX_ORIGINS {
            l.base_at("mini", &format!("s-{i}"), t0).unwrap();
        }
        l.inner.touch("mini", "s-0", t0 + GRACE);
        l.keep([], [], t0 + GRACE);
        assert_eq!(
            l.open_bases(),
            ["http://127.0.0.1:9/t/mini/s-0"],
            "the rest were unseen for the grace period"
        );
        for i in 1..MAX_ORIGINS {
            l.base_at("mini", &format!("s-{i}"), t0 + GRACE).unwrap();
        }
        l.inner.touch("mini", "s-0", t0 + GRACE);
        l.base_at("mini", "new", t0 + GRACE).unwrap();
        let open = l.open_bases();
        assert!(
            open.contains(&"http://127.0.0.1:9/t/mini/s-0".to_owned()),
            "used last"
        );
        assert!(!open.contains(&"http://127.0.0.1:9/t/mini/s-1".to_owned()));
    }

    #[test]
    fn paths_normalize_without_climbing_above_their_root() {
        assert_eq!(normalize(b"/a/./b/../c//d.md"), b"/a/c/d.md");
        assert_eq!(normalize(b"/../../x"), b"/x");
        assert_eq!(normalize(b"~/../x.md"), b"~/x.md");
    }
}
