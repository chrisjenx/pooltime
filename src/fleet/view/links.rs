//! Clickable files from remote sessions. A session shows paths on its own machine; while it is
//! open, [`Rewrite`] points its `file://` links, its links to relative paths and the file paths
//! it prints (absolute, `~/…`, or relative to the session's folder, with an optional `:LINE`) at
//! a loopback server in the view ([`Links`]: one port per session, each its own origin), which
//! fetches the file through the fleet server and hands it to the browser. Any terminal opens an
//! `http://` link, so no custom URL scheme is needed. The peek box links the paths it shows the
//! same way ([`refs`]). Audio and video come in parts, as the browser asks for them (`Range`),
//! so a player can start and seek before the whole file came; an image, recording or video
//! opened from the terminal is downloaded and opened in its own app instead, on a Mac
//! ([`Opener`]).

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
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
        opener: Option<Opener>,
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
/// links are first made. On a Mac, media opened from the terminal opens in its own app
/// ([`Opener::system`]).
pub fn serve(client: Client) -> std::io::Result<Links> {
    serve_with(client, Opener::system())
}

/// [`serve`], opening media from the terminal with `opener` (none: always in the browser).
pub fn serve_with(client: Client, opener: Option<Opener>) -> std::io::Result<Links> {
    let rt = tokio::runtime::Handle::try_current().map_err(std::io::Error::other)?;
    Ok(Links::with(How::Serve { client, rt, opener }))
}

/// How a link to a picture, recording or video opened from the terminal is shown in an app of
/// this machine instead of a browser tab: the file is downloaded into a folder of its own under
/// [`Opener::dir`] (made private, `0700`; the file `0600`, never executable) and handed to
/// [`Opener::open`] with the app to open it in ([`OPEN_EXTS`]: Preview or QuickTime Player, by
/// bundle id), which on a Mac is `open -b APP FILE`. The app is pinned: a plain `open` would
/// hand a recording to Music (which imports it into the library) or a video to TV. Only the
/// types in [`OPEN_EXTS`] are opened so, by their extension, which the saved file keeps: never
/// an app, script, installer or anything else that runs. Downloads older than [`OPEN_KEEP`], and
/// the oldest past [`OPEN_TOTAL`] in all, are removed when another is made.
#[derive(Clone)]
pub struct Opener {
    pub dir: std::path::PathBuf,
    /// Open the file (first) in the app with this bundle id (second).
    #[allow(clippy::type_complexity)]
    pub open: Arc<dyn Fn(&std::path::Path, &str) -> std::io::Result<()> + Send + Sync>,
}

impl Opener {
    /// `/usr/bin/open`, downloads in the pooltime home's `opened/` folder; none but on a Mac.
    pub fn system() -> Option<Opener> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        Some(Opener {
            dir: crate::config::Paths::resolve().home.join("opened"),
            open: Arc::new(|file: &std::path::Path, app: &str| {
                // The path is absolute, so `open` never takes it for an option.
                let status = std::process::Command::new("/usr/bin/open")
                    .arg("-b")
                    .arg(app)
                    .arg(file)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()?;
                if status.success() {
                    Ok(())
                } else {
                    Err(std::io::Error::other(format!("open exited with {status}")))
                }
            }),
        })
    }
}

/// Preview's bundle id.
pub const PREVIEW: &str = "com.apple.Preview";
/// QuickTime Player's bundle id.
pub const QUICKTIME: &str = "com.apple.QuickTimePlayerX";

/// What a link opened from the terminal opens in an app of this machine rather than the browser
/// ([`Opener`]), and in which: pictures in Preview, and the recordings and videos QuickTime
/// Player lists among its own types (MP3, MPEG-4 audio and video, AAC, WAV, AIFF, QuickTime
/// movies). Kinds the browser shows as well or better stay there: PDFs (the browser's own viewer,
/// no download), SVG (often a web page's drawing), WebM, Ogg and FLAC (not among QuickTime's
/// types), and HTML, text and code.
pub const OPEN_EXTS: &[(&str, &str)] = &[
    ("png", PREVIEW),
    ("jpg", PREVIEW),
    ("jpeg", PREVIEW),
    ("gif", PREVIEW),
    ("webp", PREVIEW),
    ("avif", PREVIEW),
    ("heic", PREVIEW),
    ("heif", PREVIEW),
    ("tif", PREVIEW),
    ("tiff", PREVIEW),
    ("bmp", PREVIEW),
    ("mp3", QUICKTIME),
    ("m4a", QUICKTIME),
    ("aac", QUICKTIME),
    ("wav", QUICKTIME),
    ("aif", QUICKTIME),
    ("aiff", QUICKTIME),
    ("mp4", QUICKTIME),
    ("m4v", QUICKTIME),
    ("mov", QUICKTIME),
];
/// How long a download opened in an app is kept.
pub const OPEN_KEEP: Duration = Duration::from_secs(24 * 3600);
/// The most the downloads opened in apps take in all; the oldest go first. A bigger file shows
/// in the browser (in parts) instead.
pub const OPEN_TOTAL: u64 = 2 << 30;
/// Most bytes asked of a machine at once, for a part of a file a browser asked for or a
/// download (under the agent's own cap per part).
const PART: u64 = 4 << 20;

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
            How::Serve { client, rt, opener } => {
                let links = Arc::downgrade(&self.inner);
                let (base, stop) =
                    listen(client.clone(), rt, opener.clone(), links, machine, session)?;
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
    opener: Option<Opener>,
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
        .fallback(absolute)
        .with_state(Origin {
            client,
            token: token.clone(),
            port,
            machine: machine.to_owned(),
            session: session.to_owned(),
            cleared: Arc::new(AtomicBool::new(false)),
            links,
            opener,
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
    /// Opens media opened from the terminal in an app of this machine.
    opener: Option<Opener>,
}

impl Origin {
    /// Whether the request names this listener as its host: a page served under another name
    /// (DNS rebinding) cannot read these.
    fn our_host(&self, headers: &HeaderMap) -> bool {
        let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
        host == Some(&format!("127.0.0.1:{}", self.port))
    }

    /// The path of the link to `path` on the machine (absolute, or `~/…`), under the token.
    fn link_path(&self, path: &str) -> String {
        let sep = if path.starts_with('/') { "" } else { "/" };
        format!(
            "{}{sep}{}",
            self.base_path(),
            String::from_utf8_lossy(&encode(path.as_bytes()))
        )
    }

    /// The links' base path: `/<token>/<machine>/<session>`.
    fn base_path(&self) -> String {
        format!(
            "/{}/{}",
            self.token,
            path_base(&self.machine, &self.session)
        )
    }
}

/// Whether the request is for a service worker, which would outlive the view and answer for
/// whatever later gets this port.
fn service_worker(headers: &HeaderMap) -> bool {
    headers.get("service-worker").is_some_and(|v| v == "script")
}

/// A request outside the token: a page's absolute URL (`<img src="/Users/me/app/shot.png">`,
/// `fetch('/home/me/app/data.json')`), which the browser resolves against the port alone. Sent
/// on to the same path under the token, but only for this port's own pages: the request must
/// come with a page of this session's as its referrer (a page under the token; files are served
/// with `Referrer-Policy: same-origin`, so only this port's own pages send one, and a browser
/// never lets a page write it). Anything else, a bare name (`/favicon.ico`) included, is a 404
/// that never reaches the machine.
async fn absolute(State(origin): State<Origin>, headers: HeaderMap, uri: Uri) -> Response {
    if !origin.our_host(&headers) || service_worker(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let base = format!("http://127.0.0.1:{}{}/", origin.port, origin.base_path());
    let from_our_page = headers
        .get(header::REFERER)
        .and_then(|r| r.to_str().ok())
        .is_some_and(|r| r.starts_with(&base));
    let path = uri.path();
    // A file on a machine is at least `/folder/name`.
    let named = path.len() > 1 && path[1..].contains('/') && !path.contains("//");
    if !from_our_page || !named {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut to = format!("{}{path}", origin.base_path());
    if let Some(q) = uri.query() {
        to.push('?');
        to.push_str(q);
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

async fn fetch(
    State(origin): State<Origin>,
    headers: HeaderMap,
    Path((machine, session, path)): Path<(String, String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    // A page served under another name (DNS rebinding) cannot read these.
    if !origin.our_host(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    // No service worker: it would outlive the view and answer for whatever later gets this port.
    if service_worker(&headers) {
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
    let mut res = match open_in_app(&origin, &headers, &path, &query) {
        Some(_) if reload(&headers) => {
            to_browser(&origin.link_path(&machine_path(path.clone())), &query)
        }
        Some(opener) => opened(&origin, opener, &machine, &session, path).await,
        None => answer(&origin, &machine, &session, path, &query, &headers).await,
    };
    if clear {
        res.headers_mut().insert(
            HeaderName::from_static("clear-site-data"),
            HeaderValue::from_static("\"storage\""),
        );
    }
    res
}

/// `~/…` is the machine's home; anything else is absolute.
fn machine_path(path: String) -> String {
    if path.starts_with("~/") {
        path
    } else {
        format!("/{path}")
    }
}

/// Where to send the browser when the machine found `path` elsewhere (a name the session wrote in
/// another folder), so a page's relative links resolve there; none when it is where asked.
fn moved(origin: &Origin, path: &str, at: Option<&str>, line: Option<u32>) -> Option<Response> {
    let at = at.filter(|at| *at != path && at.starts_with('/'))?;
    let mut to = format!(
        "{}{}",
        origin.base_path(),
        String::from_utf8_lossy(&encode(at.as_bytes()))
    );
    if let Some(n) = line {
        to.push_str(&format!("?line={n}"));
    }
    Some(match HeaderValue::from_str(&to) {
        Ok(v) => (
            StatusCode::TEMPORARY_REDIRECT,
            file_headers("text/plain; charset=utf-8"),
            [(header::LOCATION, v)],
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    })
}

/// Why a file can't be shown.
fn not_found(path: &str, machine: &str, e: &anyhow::Error) -> Response {
    (
        StatusCode::NOT_FOUND,
        file_headers("text/plain; charset=utf-8"),
        format!("{path} on {machine}: {e:#}"),
    )
        .into_response()
}

async fn answer(
    origin: &Origin,
    machine: &str,
    session: &str,
    path: String,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
) -> Response {
    let path = machine_path(path);
    let line = query
        .get("line")
        .and_then(|l| l.parse::<u32>().ok())
        .filter(|n| *n > 0);
    let sid = Some(session).filter(|s| *s != "-");
    // A part of the file (a player asking for the bytes it needs), or audio and video, which
    // come in parts as the browser reads them. A `:LINE` link is a page of the whole file.
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(parse_range);
    if line.is_none() && (range.is_some() || is_media(&path)) {
        return answer_part(origin, machine, sid, &path, range.flatten()).await;
    }
    match origin.client.file(machine, &path, sid).await {
        Ok((bytes, at)) => {
            if let Some(res) = moved(origin, &path, at.as_deref(), line) {
                return res;
            }
            let ct = content_type(&path, &bytes);
            match line {
                // Source at a line (`notes.md:12`, `app.js:40`): numbered lines.
                Some(n) if is_source(ct) && std::str::from_utf8(&bytes).is_ok() => (
                    numbered_headers(),
                    numbered(&path, &String::from_utf8_lossy(&bytes), n),
                )
                    .into_response(),
                _ => (ranged_headers(ct), bytes).into_response(),
            }
        }
        Err(e) => not_found(&path, machine, &e),
    }
}

/// One byte range a request asks for (`Range: bytes=…`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ByteRange {
    /// From the first byte to the last one (inclusive), or to the end.
    From(u64, Option<u64>),
    /// The last so many bytes.
    Last(u64),
}

/// The one byte range of a `Range` header; `None` for anything else (several ranges, another
/// unit, nonsense), which is answered with the whole file as HTTP allows.
fn parse_range(v: &str) -> Option<ByteRange> {
    let spec = v.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let num = |s: &str| -> Option<u64> {
        let s = s.trim();
        (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    match (a.trim().is_empty(), b.trim().is_empty()) {
        (true, false) => num(b).map(ByteRange::Last),
        (false, true) => num(a).map(|a| ByteRange::From(a, None)),
        (false, false) => {
            let (a, b) = (num(a)?, num(b)?);
            (b >= a).then_some(ByteRange::From(a, Some(b)))
        }
        (true, true) => None,
    }
}

/// The bytes `range` covers in a file of `size` bytes, as `start..end`; `None` when it can't be
/// satisfied (it starts past the end, or asks for no bytes).
fn resolve_range(range: ByteRange, size: u64) -> Option<std::ops::Range<u64>> {
    match range {
        ByteRange::From(a, _) if a >= size => None,
        ByteRange::From(a, b) => Some(a..b.map_or(size, |b| b.saturating_add(1).min(size))),
        ByteRange::Last(0) => None,
        ByteRange::Last(n) => Some(size.saturating_sub(n)..size),
    }
}

/// Whether the file at `path` is audio or video, by its name.
fn is_media(path: &str) -> bool {
    let ct = content_type(path, b"\xff");
    ct.starts_with("audio/") || ct.starts_with("video/")
}

/// A file a browser reads in parts: the part a `Range` asks for (206), else the whole file
/// (200), each part fetched from the machine as the browser reads, never the whole file held at
/// once. An older server or agent sends the whole file to the first request; it is then
/// answered from that.
async fn answer_part(
    origin: &Origin,
    machine: &str,
    sid: Option<&str>,
    path: &str,
    range: Option<ByteRange>,
) -> Response {
    // The first part: what the range starts with, or (for the last bytes, whose start depends on
    // the size) nothing, only the size.
    let first = match range {
        Some(ByteRange::From(a, b)) => (a, b.map_or(PART, |b| (b - a).saturating_add(1).min(PART))),
        Some(ByteRange::Last(_)) => (0, 0),
        None => (0, PART),
    };
    let got = match origin
        .client
        .file_part(machine, path, sid, Some(first))
        .await
    {
        Ok(got) => got,
        Err(e) => return not_found(path, machine, &e),
    };
    if let Some(res) = moved(origin, path, got.at.as_deref(), None) {
        return res;
    }
    let Some(size) = got.size else {
        // The whole file.
        return bytes_part(content_type(path, &got.bytes), got.bytes, range);
    };
    let span = match range {
        None => 0..size,
        Some(r) => match resolve_range(r, size) {
            Some(span) => span,
            None => return unsatisfiable(size),
        },
    };
    let mut head = got.bytes;
    if first.0 != span.start {
        head = bytes::Bytes::new();
    }
    head.truncate(usize::try_from(span.end - span.start).unwrap_or(usize::MAX));
    let ct = content_type(path, &head);
    let body = part_stream(
        origin.client.clone(),
        machine.to_owned(),
        sid.map(str::to_owned),
        path.to_owned(),
        head,
        span.clone(),
    );
    let mut h = ranged_headers(ct);
    h.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from(span.end - span.start),
    );
    if range.is_none() {
        return (h, axum::body::Body::from_stream(body)).into_response();
    }
    if let Ok(v) = HeaderValue::from_str(&content_range(&span, size)) {
        h.insert(header::CONTENT_RANGE, v);
    }
    (
        StatusCode::PARTIAL_CONTENT,
        h,
        axum::body::Body::from_stream(body),
    )
        .into_response()
}

/// `bytes FIRST-LAST/SIZE`.
fn content_range(span: &std::ops::Range<u64>, size: u64) -> String {
    format!("bytes {}-{}/{size}", span.start, span.end.saturating_sub(1))
}

/// A range past the end of a file of `size` bytes (416).
fn unsatisfiable(size: u64) -> Response {
    let mut h = file_headers("text/plain; charset=utf-8");
    if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
        h.insert(header::CONTENT_RANGE, v);
    }
    (StatusCode::RANGE_NOT_SATISFIABLE, h).into_response()
}

/// The part of the whole file `bytes` that `range` asks for (206), or all of it (200).
fn bytes_part(ct: &'static str, bytes: bytes::Bytes, range: Option<ByteRange>) -> Response {
    let size = bytes.len() as u64;
    let Some(range) = range else {
        return (ranged_headers(ct), bytes).into_response();
    };
    let Some(span) = resolve_range(range, size) else {
        return unsatisfiable(size);
    };
    let mut h = ranged_headers(ct);
    if let Ok(v) = HeaderValue::from_str(&content_range(&span, size)) {
        h.insert(header::CONTENT_RANGE, v);
    }
    let part = bytes.slice(span.start as usize..span.end as usize);
    (StatusCode::PARTIAL_CONTENT, h, part).into_response()
}

/// The bytes `span` of the file at `path`: `head` (its start, already fetched), then the rest, a
/// part at a time with the next one asked for while one is read. A part that comes short (the
/// file changed) ends the body with an error, so the browser asks again rather than taking a
/// broken file.
fn part_stream(
    client: Client,
    machine: String,
    sid: Option<String>,
    path: String,
    head: bytes::Bytes,
    span: std::ops::Range<u64>,
) -> impl futures_util::Stream<Item = std::io::Result<bytes::Bytes>> + Send + 'static {
    use futures_util::StreamExt;
    let from = span.start + head.len() as u64;
    let end = span.end;
    let offsets = (from..end).step_by(usize::try_from(PART).unwrap_or(usize::MAX));
    let rest = futures_util::stream::iter(offsets)
        .map(move |offset| {
            let (client, machine, sid, path) =
                (client.clone(), machine.clone(), sid.clone(), path.clone());
            async move {
                let len = (end - offset).min(PART);
                let got = client
                    .file_part(&machine, &path, sid.as_deref(), Some((offset, len)))
                    .await
                    .map_err(|e| std::io::Error::other(format!("{e:#}")))?;
                if got.size.is_none() || got.bytes.len() as u64 != len {
                    return Err(std::io::Error::other(format!(
                        "{path} changed while it was read"
                    )));
                }
                Ok(got.bytes)
            }
        })
        .buffered(2);
    let head = (!head.is_empty()).then_some(Ok(head));
    futures_util::stream::iter(head).chain(rest)
}

/// Whether this request opens its file in an app of this machine ([`Opener`]): a picture,
/// recording or video ([`OPEN_EXTS`]) opened from outside any page (the terminal, the address
/// bar: `Sec-Fetch-Site: none` on a top-level navigation, which a web page can't send), not a
/// prerender or prefetch (`Sec-Purpose`), with no `?browser` (the link back to the browser) or
/// `?line`. A reload of such a link (the tab saying the file was opened) is sent to the browser
/// instead ([`reload`]), so it never downloads the file again.
fn open_in_app<'a>(
    origin: &'a Origin,
    headers: &HeaderMap,
    path: &str,
    query: &HashMap<String, String>,
) -> Option<&'a Opener> {
    let opener = origin.opener.as_ref()?;
    let is = |name: &str, want: &str| headers.get(name).is_some_and(|v| v == want);
    // A prerender or prefetch (the address bar guessing what you'll open) is not a click.
    let guessed = ["sec-purpose", "purpose", "x-purpose", "x-moz"]
        .iter()
        .any(|h| headers.contains_key(*h));
    let from_outside = is("sec-fetch-dest", "document")
        && is("sec-fetch-mode", "navigate")
        && is("sec-fetch-site", "none")
        && !guessed;
    (from_outside
        && !query.contains_key("browser")
        && !query.contains_key("line")
        && open_ext(path).is_some())
    .then_some(opener)
}

/// `path`'s extension, lowercase, and the app it opens in, when it is one opened in an app
/// ([`OPEN_EXTS`]).
fn open_ext(path: &str) -> Option<(String, &'static str)> {
    let name = path.rsplit('/').next()?;
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    let app = OPEN_EXTS.iter().find(|(e, _)| *e == ext)?.1;
    Some((ext, app))
}

/// Whether a navigation is a reload (the browser asks to revalidate: `Cache-Control: max-age=0`
/// or `no-cache`, or `Pragma: no-cache`).
fn reload(headers: &HeaderMap) -> bool {
    let has = |name: &str, what: &str| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.to_ascii_lowercase().contains(what))
    };
    has("cache-control", "max-age=0")
        || has("cache-control", "no-cache")
        || has("pragma", "no-cache")
}

/// Send the browser to the file itself (`?browser=1`), keeping the rest of the query.
fn to_browser(uri_path: &str, query: &HashMap<String, String>) -> Response {
    let mut q: Vec<String> = query
        .iter()
        .filter(|(k, _)| k.as_str() != "browser")
        .map(|(k, v)| {
            format!(
                "{}={}",
                crate::cli::client::seg(k),
                crate::cli::client::seg(v)
            )
        })
        .collect();
    q.sort();
    q.push("browser=1".into());
    let to = format!("{uri_path}?{}", q.join("&"));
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

/// A safe name for a download of `path` that keeps its (allowed) extension `ext`: letters,
/// digits, spaces and `.-_+,()` of its name, others replaced, never starting with a dot or a
/// dash, at most 80 characters before the extension.
fn download_name(path: &str, ext: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or("");
    let stem = name
        .rsplit_once('.')
        .map_or(name, |(s, _)| s)
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '+' | ',' | '(' | ')') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let stem = stem.trim_start_matches(['.', '-', ' ']).trim_end();
    let stem: String = stem.chars().take(80).collect();
    let stem = if stem.is_empty() { "file" } else { &stem };
    format!("{stem}.{ext}")
}

/// Download the file at `path` (absolute or `~/…` on the machine, as the URL had it) and open it
/// in its app ([`Opener`]); the browser tab says so, with a link to show it there instead.
async fn opened(
    origin: &Origin,
    opener: &Opener,
    machine: &str,
    session: &str,
    path: String,
) -> Response {
    let path = machine_path(path);
    let sid = Some(session).filter(|s| *s != "-");
    let here = origin.link_path(&path);
    match download(origin, opener, machine, sid, &path).await {
        // Too big to keep: shown in the browser, in parts.
        Ok(None) => to_browser(&here, &HashMap::new()),
        Ok(Some((file, name, app))) => {
            let shown = name.clone();
            let open = opener.open.clone();
            let done = tokio::task::spawn_blocking(move || open(&file, app))
                .await
                .map_err(std::io::Error::other)
                .and_then(|r| r);
            let (title, said) = match done {
                Ok(()) => (
                    shown.clone(),
                    format!(
                        "Opened <b>{}</b> from {} in its app on this Mac.",
                        html_escape(&shown),
                        html_escape(machine)
                    ),
                ),
                Err(e) => (
                    shown.clone(),
                    format!(
                        "Could not open <b>{}</b> in an app: {}.",
                        html_escape(&shown),
                        html_escape(&e.to_string())
                    ),
                ),
            };
            (numbered_headers(), opened_page(&title, &said)).into_response()
        }
        Err(e) => not_found(&path, machine, &e),
    }
}

/// pooltime's own page saying what happened, with a link to the file in the browser.
fn opened_page(title: &str, said: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>{}</title><style>\
         body{{font:15px/1.5 -apple-system,system-ui,sans-serif;margin:3em auto;max-width:40em;\
         padding:0 1em}}@media(prefers-color-scheme:dark){{body{{background:#1e1e1e;color:#ddd}}\
         a{{color:#8ab4f8}}}}</style><p>{said}</p>\
         <p><a href=\"?browser=1\">Show it in the browser instead</a></p>",
        html_escape(title)
    )
}

/// Download the file at `path` into a new private folder under [`Opener::dir`] (making room
/// first, [`prune_downloads`]), a part at a time; where it is, its name and its app. `None` when
/// it is bigger than [`OPEN_TOTAL`].
async fn download(
    origin: &Origin,
    opener: &Opener,
    machine: &str,
    sid: Option<&str>,
    path: &str,
) -> anyhow::Result<Option<(std::path::PathBuf, String, &'static str)>> {
    let first = origin
        .client
        .file_part(machine, path, sid, Some((0, PART)))
        .await?;
    // Found elsewhere: that file, by its own name (which must be one opened so, too).
    let read = first
        .at
        .clone()
        .filter(|at| at.starts_with('/'))
        .unwrap_or_else(|| path.to_owned());
    let (ext, app) = open_ext(&read)
        .ok_or_else(|| anyhow::anyhow!("{read} is not a picture, recording or video"))?;
    let name = download_name(&read, &ext);
    let size = first.size.unwrap_or(first.bytes.len() as u64);
    if size > OPEN_TOTAL {
        return Ok(None);
    }
    let dir = opener.dir.clone();
    let file = {
        let name = name.clone();
        tokio::task::spawn_blocking(move || new_download(&dir, &name, OPEN_KEEP, OPEN_TOTAL - size))
            .await??
    };
    let write = |file: std::path::PathBuf, bytes: bytes::Bytes| async move {
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&file)?
                .write_all(&bytes)
        })
        .await?
    };
    write(file.clone(), first.bytes.clone()).await?;
    let mut offset = first.bytes.len() as u64;
    if first.size.is_some() {
        while offset < size {
            let len = (size - offset).min(PART);
            let got = origin
                .client
                .file_part(machine, &read, sid, Some((offset, len)))
                .await?;
            if got.bytes.len() as u64 != len {
                anyhow::bail!("{read} changed while it was downloaded");
            }
            write(file.clone(), got.bytes).await?;
            offset += len;
        }
    }
    Ok(Some((file, name, app)))
}

/// A new empty file `name` (`0600`) in a new folder of its own in `dir` (both private, `0700`),
/// after removing the folders in `dir` older than `keep` and the oldest others until they take
/// at most `room` bytes.
fn new_download(
    dir: &std::path::Path,
    name: &str,
    keep: Duration,
    room: u64,
) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    crate::fsutil::create_private_dir(dir)?;
    prune_downloads(dir, keep, room);
    let folder = dir.join(crate::util::random_hex(8));
    crate::fsutil::create_private_dir(&folder)?;
    let file = folder.join(name);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&file)?;
    Ok(file)
}

/// Remove the folders in `dir` last changed more than `keep` ago (with what is in them), then
/// the oldest of the others until what is left takes at most `room` bytes.
fn prune_downloads(dir: &std::path::Path, keep: Duration, room: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut kept: Vec<(std::time::SystemTime, u64, std::path::PathBuf)> = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let old = modified.elapsed().is_ok_and(|age| age > keep);
        if old {
            let _ = std::fs::remove_dir_all(&path);
            continue;
        }
        // Each folder holds one download; links are not followed.
        let size = std::fs::read_dir(&path)
            .map(|files| {
                files
                    .flatten()
                    .filter_map(|f| f.path().symlink_metadata().ok())
                    .filter(|m| m.is_file())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0);
        kept.push((modified, size, path));
    }
    kept.sort();
    let mut total: u64 = kept.iter().map(|k| k.1).sum();
    for (_, size, path) in kept {
        if total <= room {
            break;
        }
        if std::fs::remove_dir_all(&path).is_ok() {
            total -= size;
        }
    }
}

/// Headers for a file from a session. Its session's port is its own origin, so a page runs as
/// it would from disk (no sandbox: its scripts run and read its sibling files). `nosniff` keeps
/// text from being taken for HTML or a script, `Cross-Origin-Resource-Policy: same-origin` keeps
/// another origin (another session's page) from loading it as a script, image or style, the
/// referrer goes only to this origin (the URL holds the token: a link a page follows elsewhere
/// sends none, and an absolute URL of the page's own is told from the rest by it, see
/// [`absolute`]), and nothing is cached.
fn file_headers(content_type: &'static str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    h
}

/// [`file_headers`] for a file that may also be asked for in parts (`Range`).
fn ranged_headers(content_type: &'static str) -> HeaderMap {
    let mut h = file_headers(content_type);
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h
}

/// Headers for pooltime's own pages (numbered lines, [`numbered`]; a file opened in an app,
/// [`opened`]): they have no scripts and load nothing, and their policy keeps them so.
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
        Some("ogv") => "video/ogg",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("flac") => "audio/flac",
        Some("aif" | "aiff") => "audio/aiff",
        Some("weba") => "audio/webm",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("heic") => "image/heic",
        Some("heif") => "image/heif",
        Some("tif" | "tiff") => "image/tiff",
        Some("jxl") => "image/jxl",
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

/// The link for the address of a markdown link in a session's text (`[label](address)`): a
/// `file://` address, an absolute or `~/…` path, or one relative to the session's folder (with
/// an optional `#L12`), made for `target` as [`refs`] makes its links; none for any other
/// scheme. With it, the path it names, for showing in place of a label.
pub fn address(uri: &str, target: &Target) -> Option<(String, String)> {
    let (path, line) = link_path(uri.as_bytes(), &target.cwd)?;
    let shown = String::from_utf8_lossy(&path).into_owned();
    if shown.chars().any(char::is_control) {
        return None;
    }
    Some((target.url(&path, line)?, shown))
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
    /// sniffed, loaded by no other origin, and sending a referrer only to their own origin;
    /// pooltime's own numbered page runs nothing.
    #[test]
    fn served_files_run_in_their_origin_never_sniffed_and_refer_only_to_it() {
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
            assert_eq!(h[header::REFERRER_POLICY], "same-origin");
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
    fn a_range_header_names_one_range_of_bytes() {
        use ByteRange::*;
        assert_eq!(parse_range("bytes=0-"), Some(From(0, None)));
        assert_eq!(parse_range("bytes=0-1"), Some(From(0, Some(1))));
        assert_eq!(parse_range(" bytes=100-199 "), Some(From(100, Some(199))));
        assert_eq!(parse_range("bytes=-500"), Some(Last(500)));
        for other in [
            "bytes=0-1,4-5",
            "items=0-1",
            "bytes=5-4",
            "bytes=-",
            "bytes=a-b",
            "bytes=+1-2",
            "",
        ] {
            assert_eq!(parse_range(other), None, "{other:?}");
        }
        assert_eq!(resolve_range(From(0, None), 10), Some(0..10));
        assert_eq!(resolve_range(From(2, Some(4)), 10), Some(2..5));
        assert_eq!(
            resolve_range(From(8, Some(99)), 10),
            Some(8..10),
            "cut at the end"
        );
        assert_eq!(resolve_range(Last(3), 10), Some(7..10));
        assert_eq!(resolve_range(Last(30), 10), Some(0..10));
        assert_eq!(resolve_range(From(10, None), 10), None, "past the end");
        assert_eq!(resolve_range(Last(0), 10), None);
        assert_eq!(resolve_range(From(0, None), 0), None, "an empty file");
        assert_eq!(
            parse_range("bytes=0-18446744073709551615"),
            Some(From(0, Some(u64::MAX)))
        );
        assert_eq!(
            resolve_range(From(0, Some(u64::MAX)), 10),
            Some(0..10),
            "no overflow"
        );
        assert_eq!(content_range(&(7..10), 10), "bytes 7-9/10");
    }

    #[test]
    fn audio_and_video_are_known_by_their_names() {
        for f in [
            "a.mp3", "a.M4A", "a.wav", "a.ogg", "a.opus", "a.flac", "a.aac", "a.aiff", "v.mp4",
            "v.m4v", "v.mov", "v.webm", "v.ogv",
        ] {
            assert!(is_media(f), "{f}");
        }
        for f in ["a.png", "a.html", "a.vtt", "noext", "a.pdf"] {
            assert!(!is_media(f), "{f}");
        }
        assert_eq!(content_type("s.vtt", b""), "text/vtt; charset=utf-8");
        assert_eq!(content_type("v.mov", b""), "video/quicktime");
        assert_eq!(content_type("p.heic", b""), "image/heic");
    }

    #[test]
    fn only_pictures_recordings_and_videos_open_in_an_app() {
        for f in [
            "/a/shot.PNG",
            "/a/b.jpeg",
            "/a/c.heic",
            "/a/d.mp3",
            "/a/e.mov",
            "/a/f.m4a",
        ] {
            assert!(open_ext(f).is_some(), "{f}");
        }
        for f in [
            "/a/x.app",
            "/a/x.command",
            "/a/x.sh",
            "/a/x.pkg",
            "/a/x.dmg",
            "/a/x.html",
            "/a/x.svg",
            "/a/x.pdf",
            "/a/x.webm",
            "/a/x.ogg",
            "/a/x.flac",
            "/a/x.png.command",
            "/a/x.terminal",
            "/a/x.workflow",
            "/a/x",
            "/a.png/x",
        ] {
            assert_eq!(open_ext(f), None, "{f}");
        }
        assert_eq!(open_ext("/a/Shot.PNG"), Some(("png".into(), PREVIEW)));
        // Pinned apps: never Music (which imports a recording), Books or TV.
        for (f, app) in [
            ("/a/x.jpg", PREVIEW),
            ("/a/x.heic", PREVIEW),
            ("/a/x.mp3", QUICKTIME),
            ("/a/x.m4a", QUICKTIME),
            ("/a/x.wav", QUICKTIME),
            ("/a/x.aif", QUICKTIME),
            ("/a/x.aiff", QUICKTIME),
            ("/a/x.aac", QUICKTIME),
            ("/a/x.m4v", QUICKTIME),
            ("/a/x.mp4", QUICKTIME),
            ("/a/x.MOV", QUICKTIME),
        ] {
            assert_eq!(open_ext(f).map(|(_, a)| a), Some(app), "{f}");
        }
        // Not among QuickTime's types: the browser plays it.
        assert_eq!(open_ext("/a/x.flac"), None);
    }

    #[test]
    fn a_reload_is_told_from_a_click() {
        let h = |pairs: &[(&'static str, &'static str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.append(*k, HeaderValue::from_static(v));
            }
            m
        };
        assert!(reload(&h(&[("cache-control", "max-age=0")])));
        assert!(reload(&h(&[("cache-control", "no-cache")])));
        assert!(reload(&h(&[("pragma", "no-cache")])));
        assert!(!reload(&h(&[])));
        assert!(!reload(&h(&[("cache-control", "max-age=60")])));
    }

    #[test]
    fn a_download_gets_a_safe_name_with_its_extension() {
        assert_eq!(
            download_name("/a/Screen Shot (2).PNG", "png"),
            "Screen Shot (2).png"
        );
        assert_eq!(download_name("/a/..hidden.mp4", "mp4"), "hidden.mp4");
        assert_eq!(download_name("/a/-rf.mov", "mov"), "rf.mov");
        assert_eq!(download_name("/a/.png", "png"), "file.png");
        assert_eq!(
            download_name("/a/a;b$c`d\u{202e}e.mp3", "mp3"),
            "a_b_c_d_e.mp3"
        );
        assert_eq!(download_name("/a/café.jpg", "jpg"), "café.jpg");
        let long = format!("/a/{}.png", "x".repeat(300));
        assert_eq!(
            download_name(&long, "png"),
            format!("{}.png", "x".repeat(80))
        );
    }

    /// A download goes into a new private folder of its own, as a private file; folders past
    /// their time go when the next one is made.
    #[test]
    fn downloads_are_private_and_old_ones_go() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("opened");
        let a = new_download(&dir, "a.png", OPEN_KEEP, OPEN_TOTAL).unwrap();
        let b = new_download(&dir, "a.png", OPEN_KEEP, OPEN_TOTAL).unwrap();
        assert_ne!(a, b, "each in a folder of its own");
        let mode = |p: &std::path::Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(a.parent().unwrap()), 0o700);
        assert_eq!(mode(&a), 0o600);
        assert_eq!(a.file_name().unwrap(), "a.png");
        // Nothing is kept for a zero time: the next download removes both earlier ones.
        std::thread::sleep(Duration::from_millis(20));
        let c = new_download(&dir, "c.mp4", Duration::ZERO, OPEN_TOTAL).unwrap();
        assert!(!a.exists() && !b.exists());
        assert!(c.exists());
        // Past the room left, the oldest go first.
        std::fs::write(&c, vec![0u8; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let d2 = new_download(&dir, "d.mp4", OPEN_KEEP, OPEN_TOTAL).unwrap();
        std::fs::write(&d2, vec![0u8; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let e = new_download(&dir, "e.mp4", OPEN_KEEP, 150).unwrap();
        assert!(!c.exists(), "the oldest went");
        assert!(d2.exists() && e.exists(), "the rest fit");
    }

    #[test]
    fn paths_normalize_without_climbing_above_their_root() {
        assert_eq!(normalize(b"/a/./b/../c//d.md"), b"/a/c/d.md");
        assert_eq!(normalize(b"/../../x"), b"/x");
        assert_eq!(normalize(b"~/../x.md"), b"~/x.md");
    }
}
