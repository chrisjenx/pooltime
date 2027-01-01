//! A question's page in the browser, on which its owner answers it, also with pictures (#714;
//! docs/superpowers/specs/2026-12-31-answer-on-page-design.md).
//!
//! The page is a private file with a key for just that question. Nothing is served at the port that it calls:
//! every call needs the key, comes from a file (`Origin: null`) and names the port as its host. The key is good
//! for the first page that uses it, and ends when a second one comes. The view sends the answer itself, by what
//! it showed ([`question`]); it is held for a moment first, and can be taken back meanwhile.

mod question;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Router;
use base64::Engine;
use serde::Deserialize;
use serde_json::json;
use sha2::Digest;
use tokio::sync::Notify;

pub use question::Of;
use question::{Given, Loaded, Picture, Read, Way};

use super::client::Client;
use super::links::Links;
use super::page::{self, Came};
use crate::fsutil;

const STYLE: &str = include_str!("page.css");
const SCRIPT: &str = include_str!("page.js");
const PAGE: &str = include_str!("page.html");
/// What a page's file is called before its own part: one of the names that sessions may not read
/// (`secrets::guard`).
const FILE: &str = ".page.tmp-";
const KEY: &str = "x-pooltime-key";
const WHO: &str = "x-pooltime-page";

/// How long an answer is held, in which it can be taken back.
const HOLD: Duration = Duration::from_secs(5);
/// How long a key waits for its page.
const COMES_UP: Duration = Duration::from_secs(60);
/// How often the question is read while its page asks.
const EVERY: Duration = Duration::from_secs(2);
/// A page in which something was written this lately is in use.
const IN_USE: Duration = Duration::from_secs(600);
/// How long what the page sends may take to arrive.
const BODY: Duration = Duration::from_secs(30);
/// The most pictures of one answer, the largest, and all together.
const PICTURES: usize = 8;
const LARGEST: usize = 10 << 20;
const TOGETHER: usize = 40 << 20;

/// The questions' pages of this view.
#[derive(Clone)]
pub struct Pages(Arc<Inner>);

struct Inner {
    client: Client,
    links: Links,
    dir: PathBuf,
    rt: tokio::runtime::Handle,
    /// Says something in the view.
    say: Box<dyn Fn(String) + Send + Sync>,
    port: tokio::sync::OnceCell<u16>,
    /// By the SHA-256 of their keys.
    open: Mutex<HashMap<String, Arc<Page>>>,
    hold: Duration,
    /// The view ends: nothing is held any longer.
    ends: Notify,
    ending: std::sync::atomic::AtomicBool,
}

struct Page {
    file: PathBuf,
    of: tokio::sync::Mutex<Of>,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    /// The page that has the key.
    by: Option<String>,
    it: Option<Loaded>,
    read_at: Option<Instant>,
    is: Is,
    /// Said once, beside Send.
    note: Option<String>,
    pictures: Vec<(String, Picture)>,
    typed: Option<Instant>,
    begun: bool,
    /// Another one for each answer: one that was taken back goes nowhere.
    turn: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Is {
    #[default]
    Open,
    OnlyThere(String),
    Held(Instant),
    Sending,
    /// It is tried again; whether it can still be taken back.
    Waiting(String, bool),
    Sent,
    Over(String),
}

impl Page {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Now {
    fn on_its_way(&self) -> bool {
        matches!(self.is, Is::Held(_) | Is::Sending | Is::Waiting(..))
    }

    /// What was read of the question, while no answer is on its way.
    fn take(&mut self, read: Read) {
        (self.is, self.it) = match read {
            Read::Open(it) => (Is::Open, Some(*it)),
            Read::OnlyThere(it, why) => (Is::OnlyThere(why), Some(*it)),
            Read::Over(why) => (Is::Over(why), self.it.take()),
        };
    }

    /// What the page is told, with the question unless it `has` it.
    fn told(&mut self, has: Option<&str>) -> serde_json::Value {
        let mut out = match &self.is {
            Is::Open => json!({"state": "open"}),
            Is::OnlyThere(why) => json!({"state": "terminal", "why": why}),
            Is::Held(until) => {
                let left = until.saturating_duration_since(Instant::now());
                json!({"state": "held", "left": left.as_secs_f32().ceil() as u32})
            }
            Is::Sending => json!({"state": "sending"}),
            Is::Waiting(why, back) => json!({"state": "waiting", "why": why, "back": back}),
            Is::Sent => json!({"state": "sent"}),
            Is::Over(why) => json!({"state": "over", "why": why}),
        };
        let ask = self.it.as_ref().map(|i| &i.ask);
        if let Some(ask) = ask.filter(|a| has != Some(&a.version)) {
            out["ask"] = json!(ask);
        }
        if let Some(note) = self.note.take() {
            out["note"] = json!(note);
        }
        out
    }
}

fn hashed(key: &str) -> String {
    hex::encode(sha2::Sha256::digest(key.as_bytes()))
}

/// `'sha256-…'` of `text`, as a policy names the one script or style that it allows.
fn allowed(text: &str) -> String {
    let hash = sha2::Sha256::digest(text.as_bytes());
    let hash = base64::engine::general_purpose::STANDARD.encode(hash);
    format!("'sha256-{hash}'")
}

/// The page that calls `port` with `key`. Nothing of a question stands in it.
fn page(port: u16, key: &str) -> String {
    let policy = format!(
        "default-src 'none'; script-src {}; style-src {}; connect-src http://127.0.0.1:{port}; \
         img-src blob:; base-uri 'none'; form-action 'none'",
        allowed(SCRIPT),
        allowed(STYLE),
    );
    PAGE.replace("{policy}", &policy)
        .replace("{with}", &json!({"port": port, "key": key}).to_string())
        .replace("{style}", STYLE)
        .replace("{script}", SCRIPT)
}

/// Remove the files of pages that never came up, of a view that is gone.
fn clear(dir: &std::path::Path) {
    for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let its = f.file_name().to_string_lossy().contains(FILE);
        let age = f.metadata().and_then(|m| m.modified()).ok();
        let old = age
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|a| a > 5 * COMES_UP);
        if its && old {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

impl Pages {
    /// `dir` is the view's own folder, and `say` tells its owner something there. On the current runtime.
    pub fn new(
        client: Client,
        links: Links,
        dir: PathBuf,
        say: impl Fn(String) + Send + Sync + 'static,
    ) -> Pages {
        Pages::holding(client, links, dir, say, HOLD)
    }

    fn holding(
        client: Client,
        links: Links,
        dir: PathBuf,
        say: impl Fn(String) + Send + Sync + 'static,
        hold: Duration,
    ) -> Pages {
        let rt = tokio::runtime::Handle::current();
        let old = dir.clone();
        rt.spawn_blocking(move || clear(&old));
        Pages(Arc::new(Inner {
            client,
            links,
            dir,
            rt,
            say: Box::new(say),
            port: tokio::sync::OnceCell::new(),
            open: Mutex::default(),
            hold,
            ends: Notify::new(),
            ending: Default::default(),
        }))
    }

    fn all(&self) -> MutexGuard<'_, HashMap<String, Arc<Page>>> {
        self.0.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Open the page of `of` in the browser, without waiting for it.
    pub fn open(&self, of: Of) {
        let pages = self.clone();
        self.0.rt.spawn(async move {
            let made = match pages.make(of).await {
                Ok((key, file)) => {
                    let url = format!("file://{}", file.display());
                    let opened =
                        tokio::task::spawn_blocking(move || crate::cli::client::open_browser(&url));
                    match opened.await {
                        Ok(true) => Ok(()),
                        _ => {
                            pages.all().remove(&hashed(&key));
                            let _ = std::fs::remove_file(&file);
                            Err("There is no browser here to open the question in.")
                        }
                    }
                }
                Err(e) => {
                    super::relay::debug_log(&format!("a question's page: {e}"));
                    Err("The question's page can't be opened here.")
                }
            };
            if let Err(why) = made {
                (pages.0.say)(why.into());
            }
        });
    }

    /// A page for `of`: its key, and its file.
    async fn make(&self, of: Of) -> std::io::Result<(String, PathBuf)> {
        let port = *self.0.port.get_or_try_init(|| self.listen()).await?;
        let key = crate::util::random_hex(32);
        let file = self
            .0
            .dir
            .join(format!("{FILE}{}.html", crate::util::random_hex(8)));
        let (to, text) = (file.clone(), page(port, &key));
        let write = move || fsutil::atomic_write_relaxed(&to, text.as_bytes(), 0o600);
        tokio::task::spawn_blocking(write)
            .await
            .map_err(std::io::Error::other)??;
        let one = Arc::new(Page {
            file: file.clone(),
            of: tokio::sync::Mutex::new(of),
            now: Mutex::default(),
        });
        self.all().insert(hashed(&key), one.clone());
        // One that no page came up for ends.
        let (pages, its) = (Arc::downgrade(&self.0), hashed(&key));
        self.0.rt.spawn(async move {
            tokio::time::sleep(COMES_UP).await;
            if let Some(pages) = pages.upgrade().filter(|_| one.now().by.is_none()) {
                let pages = Pages(pages);
                if pages.all().remove(&its).is_none() {
                    return;
                }
                let _ = std::fs::remove_file(&one.file);
                (pages.0.say)(
                    "The question's page never came up in your browser: open it again.".into(),
                );
            }
        });
        Ok((key, file))
    }

    async fn listen(&self) -> std::io::Result<u16> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let app = self.router(port);
        self.0
            .rt
            .spawn(async move { axum::serve(listener, app).await });
        Ok(port)
    }

    fn router(&self, port: u16) -> Router {
        Router::new()
            .fallback(call)
            .with_state((self.clone(), port))
    }

    /// A click on `url` in the session that has `board`: the file that its board names as a question's page
    /// opens that question's page here. Whether it is looked at; anything else opens as ever.
    pub fn clicked(&self, machine: &str, session: &str, board: &str, url: &str) -> bool {
        let base = self.0.links.target(machine, session, "");
        let path = base.and_then(|t| url.strip_prefix(&t.base?).map(str::to_owned));
        let path = path.filter(|p| p.ends_with(".html"));
        let path = path.and_then(|p| super::links::decode(p.as_bytes()));
        let Some(path) = path.and_then(|p| String::from_utf8(p).ok()) else {
            return false;
        };
        let (pages, url) = (self.clone(), url.to_owned());
        let (at, board) = ((machine.to_owned(), session.to_owned()), board.to_owned());
        self.0.rt.spawn(async move {
            let got = pages.0.client.file(&at.0, &board, Some(&at.1));
            let got = tokio::time::timeout(Duration::from_secs(5), got).await;
            let got = got.ok().and_then(Result::ok);
            let its = got.and_then(|(b, _)| question::Board::of(&b, at.clone()).ok());
            match its.and_then(|b| b.with_page(&path)) {
                Some(id) => pages.open(Of::Board {
                    session: at.1,
                    id: Some(id),
                }),
                None => {
                    let open = move || crate::cli::client::open_browser(&url);
                    let _ = tokio::task::spawn_blocking(open).await;
                }
            }
        });
        true
    }

    /// Nothing is on its way, and nobody writes on a page.
    pub fn settled(&self, now: Instant) -> bool {
        let used = |p: &Arc<Page>| {
            let n = p.now();
            n.on_its_way() || super::app::within(n.typed, now, IN_USE)
        };
        !self.all().values().any(used)
    }

    /// The view ends: what is held goes now. Done when nothing is on its way.
    pub async fn end(&self) {
        self.0
            .ending
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.0.ends.notify_waiters();
        let going = || self.all().values().any(|p| p.now().on_its_way());
        while going() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Remove the files of pages that didn't come up: with the view they have nobody to call.
    pub fn tidy(&self) {
        for p in self.all().values().filter(|p| p.now().by.is_none()) {
            let _ = std::fs::remove_file(&p.file);
        }
    }

    /// Whether [`Self::end`] has something to wait for.
    pub fn going(&self) -> bool {
        self.all().values().any(|p| p.now().on_its_way())
    }

    /// Read the question again if that is due, unless an answer is on its way.
    async fn refresh(&self, page: &Page) -> anyhow::Result<()> {
        let mut of = page.of.lock().await;
        let due = {
            let n = page.now();
            let done = matches!(n.is, Is::Sent | Is::Over(_)) || n.on_its_way();
            !done && !super::app::within(n.read_at, Instant::now(), EVERY)
        };
        if !due {
            return Ok(());
        }
        let got = question::read(&self.0.client, &self.0.links, &mut of).await;
        let mut n = page.now();
        n.read_at = Some(Instant::now());
        match got {
            Ok(read) if !n.on_its_way() => n.take(read),
            Ok(_) => {}
            // What is shown stays: it is compared before anything goes.
            Err(_) if n.it.is_some() => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Tell the server that the owner began to answer a dialog: no assistant closes it under them.
    fn begun(&self, page: &Arc<Page>) {
        let mut n = page.now();
        let its = n.it.as_ref().and_then(|i| match &i.to {
            question::To::Dialog {
                session, dialog, ..
            } => Some((session.clone(), dialog.clone())),
            _ => None,
        });
        if let Some((session, dialog)) = its.filter(|_| !std::mem::replace(&mut n.begun, true)) {
            let (client, page) = (self.0.client.clone(), page.clone());
            self.0.rt.spawn(async move {
                if !super::begun::tell(&client, &session, &dialog).await {
                    page.now().begun = false;
                }
            });
        }
    }

    /// The owner pressed Send: hold the answer for a moment, then hand it over.
    fn answer(&self, page: &Arc<Page>, a: Answer) -> Result<(), (StatusCode, &'static str)> {
        let mut n = page.now();
        let it = n.it.clone().filter(|_| n.is == Is::Open);
        let it = it.ok_or((
            StatusCode::CONFLICT,
            "Not sent: this question takes no answer now.",
        ))?;
        if it.ask.version != a.version {
            return Err((
                StatusCode::CONFLICT,
                "Not sent: the question changed. Look at it again.",
            ));
        }
        if let Some(why) = it.refuses(&a.answers) {
            return Err((StatusCode::BAD_REQUEST, why));
        }
        let mut pictures = Vec::new();
        for id in a.answers.iter().flat_map(|g| &g.pictures) {
            let its = n.pictures.iter().find(|(i, _)| i == id);
            let (_, p) = its.ok_or((
                StatusCode::BAD_REQUEST,
                "A picture is missing: add it again.",
            ))?;
            pictures.push(p.clone());
        }
        if pictures.len() > PICTURES {
            return Err((StatusCode::BAD_REQUEST, "At most 8 pictures."));
        }
        n.turn += 1;
        n.is = Is::Held(Instant::now() + self.0.hold);
        let (pages, its, turn) = (self.clone(), page.clone(), n.turn);
        self.0
            .rt
            .spawn(async move { pages.deliver(its, turn, it, a.answers, pictures).await });
        Ok(())
    }

    async fn deliver(
        self,
        page: Arc<Page>,
        turn: u64,
        mut it: Loaded,
        given: Vec<Given>,
        pictures: Vec<Picture>,
    ) {
        let ends = || self.0.ending.load(std::sync::atomic::Ordering::SeqCst);
        let ended = self.0.ends.notified();
        if !ends() {
            let _ = tokio::time::timeout(self.0.hold, ended).await;
        }
        let mut way = Way::new(pictures.len());
        // Whether this answer is still wanted, and then what it is now.
        let is = |now: Is| {
            let mut n = page.now();
            let mine = n.turn == turn;
            if mine {
                n.is = now;
            }
            mine
        };
        loop {
            if !is(Is::Sending) {
                return;
            }
            let wanted = || page.now().turn == turn;
            let came = self
                .go(&page, &mut it, &given, &pictures, &mut way, &wanted)
                .await;
            let next = match came {
                Ok(()) => Is::Sent,
                Err(Stop::Unwanted) => return,
                Err(Stop::Now(read)) => {
                    let mut n = page.now();
                    if n.turn == turn {
                        n.take(*read);
                        n.note = Some("Not sent: the question changed. Look at it again.".into());
                    }
                    return;
                }
                Err(Stop::Came(Came::Taken)) => Is::Sent,
                Err(Stop::Came(Came::Over(why))) => {
                    Is::Over(format!("Your answer was not used: {why}."))
                }
                Err(Stop::Came(Came::Refused(why))) => {
                    let mut n = page.now();
                    n.note = Some(format!("Not sent: {why}"));
                    (n.is, n.read_at) = (Is::Open, None);
                    return;
                }
                Err(Stop::Came(Came::Later { maybe })) => {
                    if maybe {
                        way.tried.get_or_insert_with(Instant::now);
                    }
                    let (why, back) = match way.tried {
                        Some(_) => ("It may be there already.", false),
                        None => ("Its machine or the fleet server doesn't answer.", true),
                    };
                    if !is(Is::Waiting(why.into(), back)) {
                        return;
                    }
                    tokio::time::sleep(page::AGAIN).await;
                    continue;
                }
            };
            is(next);
            // They are gone from here, whatever else becomes of the page.
            page.now().pictures.clear();
            return;
        }
    }

    /// One try: the pictures first, then the answer, if the question is still the one that was shown.
    async fn go(
        &self,
        page: &Page,
        it: &mut Loaded,
        given: &[Given],
        pictures: &[Picture],
        way: &mut Way,
        wanted: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), Stop> {
        // Sent again it is known by its id, and the question may be over because of it.
        if way.tried.is_none() {
            self.same(page, it).await?;
            it.bring(&self.0.client, pictures, way).await?;
            if !pictures.is_empty() {
                self.same(page, it).await?;
                // It may be on another machine by now.
                it.bring(&self.0.client, pictures, way).await?;
            }
            if !wanted() {
                return Err(Stop::Unwanted);
            }
            let started = Instant::now();
            let got = it.send(&self.0.client, given, pictures, way).await;
            if matches!(got, Err(Came::Later { maybe: true })) {
                way.tried = Some(started);
            }
            return Ok(got?);
        }
        Ok(it.send(&self.0.client, given, pictures, way).await?)
    }

    async fn same(&self, page: &Page, it: &mut Loaded) -> Result<(), Stop> {
        let mut of = page.of.lock().await;
        match question::read(&self.0.client, &self.0.links, &mut of).await {
            Ok(Read::Open(new)) if new.ask.version == it.ask.version => {
                *it = *new;
                Ok(())
            }
            Ok(read) => Err(Stop::Now(Box::new(read))),
            Err(_) => Err(Came::Later { maybe: false }.into()),
        }
    }
}

/// Why a try ended without the answer being taken.
enum Stop {
    /// The question is another one now, or over.
    Now(Box<Read>),
    /// It was stopped meanwhile.
    Unwanted,
    Came(Came),
}

impl From<Came> for Stop {
    fn from(c: Came) -> Stop {
        Stop::Came(c)
    }
}

#[derive(Deserialize)]
struct Answer {
    version: String,
    answers: Vec<Given>,
}

/// The kind of picture that `bytes` are, by how they begin.
fn ext(bytes: &[u8]) -> Option<&'static str> {
    Some(match bytes {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => "png",
        [0xff, 0xd8, 0xff, ..] => "jpg",
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "webp",
        _ => return None,
    })
}

/// Every request to the port.
async fn call(
    State((pages, port)): State<(Pages, u16)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let is = |name: header::HeaderName, v: &str| {
        let mut all = headers.get_all(name).iter();
        all.next().is_some_and(|h| h.as_bytes() == v.as_bytes()) && all.next().is_none()
    };
    // Only a file asks, and only by this address: no website, and none under a name of its own.
    if !is(header::HOST, &format!("127.0.0.1:{port}")) || !is(header::ORIGIN, "null") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut res = match method {
        Method::OPTIONS => StatusCode::NO_CONTENT.into_response(),
        Method::POST => match answered(&pages, uri.path(), &headers, body).await {
            Ok(r) => r,
            Err((status, why)) => (status, why).into_response(),
        },
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    for (name, v) in [
        ("access-control-allow-origin", "null"),
        ("access-control-allow-methods", "POST"),
        (
            "access-control-allow-headers",
            "content-type, x-pooltime-key, x-pooltime-page",
        ),
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
    ] {
        res.headers_mut().insert(name, HeaderValue::from_static(v));
    }
    res
}

type Refusal = (StatusCode, String);

async fn answered(
    pages: &Pages,
    path: &str,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response, Refusal> {
    let of = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let none = || (StatusCode::FORBIDDEN, String::new());
    let key = hashed(of(KEY).ok_or_else(none)?);
    let page = pages.all().get(&key).cloned().ok_or_else(none)?;
    let who = of(WHO)
        .filter(|w| (8..=64).contains(&w.len()))
        .ok_or_else(none)?;
    let first = {
        let mut n = page.now();
        match &n.by {
            Some(by) if by == who => false,
            None => {
                n.by = Some(who.to_owned());
                true
            }
            // Two had the file: nothing that came with this key counts any more.
            Some(_) => {
                n.turn += 1;
                let sent = matches!(n.is, Is::Sent | Is::Sending | Is::Waiting(_, false));
                n.is = Is::Over(String::new());
                drop(n);
                pages.all().remove(&key);
                (pages.0.say)(match sent {
                    true => "A question's page was opened twice, and an answer may be out: look at the question.".into(),
                    false => "A question's page was opened twice, so it takes no answer: open it again.".into(),
                });
                return Err(none());
            }
        }
    };
    if first {
        let file = page.file.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(file)).await;
    }
    // Read only now: nobody without the key makes the view hold anything.
    let most = match path {
        "/picture" => LARGEST + 1,
        _ => 256 << 10,
    };
    let body = tokio::time::timeout(BODY, axum::body::to_bytes(body, most)).await;
    let body = body.ok().and_then(Result::ok).ok_or((
        StatusCode::PAYLOAD_TOO_LARGE,
        "That is too large.".to_owned(),
    ))?;
    let bad = || (StatusCode::BAD_REQUEST, "That can't be read.".to_owned());
    match path {
        "/now" => {
            #[derive(Deserialize)]
            struct Has {
                #[serde(default)]
                typed: bool,
                version: Option<String>,
            }
            let has: Has = serde_json::from_slice(&body).map_err(|_| bad())?;
            if has.typed {
                page.now().typed = Some(Instant::now());
                pages.begun(&page);
            }
            let wait = |e: anyhow::Error| (StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}"));
            pages.refresh(&page).await.map_err(wait)?;
            let told = page.now().told(has.version.as_deref());
            Ok(axum::Json(told).into_response())
        }
        "/shown" => {
            #[derive(Deserialize)]
            struct Which {
                n: usize,
            }
            let w: Which = serde_json::from_slice(&body).map_err(|_| bad())?;
            let gone = || {
                (
                    StatusCode::NOT_FOUND,
                    "the session that has it is gone".to_owned(),
                )
            };
            let from = page
                .now()
                .it
                .as_ref()
                .and_then(|i| i.from.get(w.n)?.clone());
            let (machine, session, path) = from.ok_or_else(gone)?;
            let kind = page::picture_kind(&path);
            let kind = kind.ok_or((StatusCode::NOT_FOUND, "it is no picture".to_owned()))?;
            let got = pages.0.client.file(&machine, &path, Some(&session)).await;
            let (bytes, _) = got.map_err(|e| (StatusCode::NOT_FOUND, format!("{e:#}")))?;
            Ok(([(header::CONTENT_TYPE, kind)], bytes).into_response())
        }
        "/picture" => {
            let ext = ext(&body).ok_or((
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Not sent: only PNG, JPEG, GIF or WebP.".to_owned(),
            ))?;
            let mut n = page.now();
            let all: usize = n.pictures.iter().map(|(_, p)| p.bytes.len()).sum();
            if n.is != Is::Open || body.len() > LARGEST {
                return Err((
                    StatusCode::CONFLICT,
                    "Not sent: it takes no picture now.".into(),
                ));
            }
            // One that was taken out again on the page may still be here.
            if n.pictures.len() >= 2 * PICTURES || all + body.len() > TOGETHER {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Not sent: at most 8 pictures, 40 MB together.".into(),
                ));
            }
            let id = crate::util::random_hex(8);
            n.pictures.push((id.clone(), Picture { ext, bytes: body }));
            Ok(axum::Json(json!({"id": id})).into_response())
        }
        "/drop" => {
            #[derive(Deserialize)]
            struct Which {
                id: String,
            }
            let w: Which = serde_json::from_slice(&body).map_err(|_| bad())?;
            page.now().pictures.retain(|(id, _)| *id != w.id);
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        "/answer" => {
            let a: Answer = serde_json::from_slice(&body).map_err(|_| bad())?;
            pages
                .answer(&page, a)
                .map_err(|(s, why)| (s, why.to_owned()))?;
            let told = page.now().told(None);
            Ok(axum::Json(told).into_response())
        }
        "/back" => {
            let mut n = page.now();
            if matches!(n.is, Is::Held(_) | Is::Waiting(_, true)) {
                n.turn += 1;
                (n.is, n.read_at) = (Is::Open, None);
            }
            Ok(axum::Json(n.told(None)).into_response())
        }
        _ => Err((StatusCode::NOT_FOUND, String::new())),
    }
}
