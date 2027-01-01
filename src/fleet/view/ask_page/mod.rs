//! A question's page in the browser, on which its owner answers it, also with pictures (#714;
//! docs/superpowers/specs/2026-12-31-answer-on-page-design.md).
//!
//! The page is a private file with a key for just that question. Nothing is served at the port that it calls:
//! every call needs the key, comes from a file (`Origin: null`) and names the port as its host. The key is good
//! for the first page that uses it, and ends when a second one comes. The view sends the answer itself, by what
//! it showed ([`question`]), at once, and is told itself what goes there ([`Tell`]). What the owner answers
//! in the view its page shows in turn ([`Pages::here`]).

mod question;
mod stack;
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
use tokio::sync::watch;

pub use question::{visible, Of};
use question::{Given, Loaded, Picture, Read, To, Way};
use stack::Tab;
pub use stack::Waiting;

use super::client::Client;
use super::links::Links;
use super::page::{self, Came, FromWeb, Here};
use crate::fleet::proto::Snapshot;
use crate::fleet::retry;
use crate::fsutil;

const STYLE: &str = include_str!("page.css");
const SCRIPT: &str = include_str!("page.js");
const PAGE: &str = include_str!("page.html");
/// What a page's file is called before its own part: one of the names that sessions may not read
/// (`secrets::guard`).
const FILE: &str = ".page.tmp-";
const KEY: &str = "x-pooltime-key";
const WHO: &str = "x-pooltime-page";
/// Which of the questions that the page was shown a call is about.
const STEP: &str = "x-pooltime-step";

/// A page takes no answer sooner after it came up (page.js says so first). Where two had the file, the key has
/// ended by then.
const SETTLED: Duration = Duration::from_millis(1500);
/// How long Send waits for what comes of it, before the page hears that it is still on its way.
const COMES_OF_IT: Duration = Duration::from_secs(10);
/// How long a key waits for its page.
const COMES_UP: Duration = Duration::from_secs(60);
/// How often the question is read while its page asks, and how long that waits for something new.
const EVERY: Duration = Duration::from_secs(if cfg!(test) { 60 } else { 2 });
/// How long until one that couldn't be handed over is tried again.
const AGAIN: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    page::AGAIN
};
/// How long a page still goes by what was answered in the view, once the view says nothing more of it.
const AWAY: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });
/// A page in which something was written this lately is in use.
const IN_USE: Duration = Duration::from_secs(600);
/// How long what the page sends may take to arrive.
const BODY: Duration = Duration::from_secs(30);
/// The most pictures of one answer, the largest, and all together.
const PICTURES: usize = 8;
const LARGEST: usize = 10 << 20;
const TOGETHER: usize = 40 << 20;

/// The fleet's sessions as the view heard of them last; `None` while it hears nothing.
pub type Listed = watch::Receiver<Option<Arc<Snapshot>>>;

/// What the view itself is told.
#[derive(Clone, Debug)]
pub enum Tell {
    /// Something to say.
    Trouble(String),
    /// The owner pressed Send.
    Goes(FromWeb),
    /// The answer of this `id` can't be handed over now, and is tried again; with `back` it can still be
    /// taken back.
    Waits { id: String, back: bool },
    /// It is tried again now.
    Again { id: String },
    /// It was not taken: the page has it again.
    Back(FromWeb),
    /// `who` has the answer, in the list of this `rev` for a question on one. Without `answer` it was to
    /// a question that the view's own page doesn't have.
    Arrived {
        who: String,
        answer: Option<FromWeb>,
        rev: u64,
    },
}

/// The questions' pages of this view.
#[derive(Clone)]
pub struct Pages(Arc<Inner>);

struct Inner {
    client: Client,
    links: Links,
    dir: PathBuf,
    rt: tokio::runtime::Handle,
    tell: Box<dyn Fn(Tell) + Send + Sync>,
    listed: Listed,
    port: tokio::sync::OnceCell<u16>,
    /// By the SHA-256 of their keys.
    open: Mutex<HashMap<String, Arc<Tab>>>,
    /// What waits on the assistants' pages, by their lists.
    stacks: Mutex<HashMap<String, Vec<Waiting>>>,
}

/// One question of a page in the browser.
struct Page {
    of: tokio::sync::Mutex<Of>,
    now: Mutex<Now>,
    /// Something of `now` is another: the page hears of it at once.
    turned: Arc<watch::Sender<()>>,
}

#[derive(Default)]
struct Now {
    came_up: Option<Instant>,
    /// A second page came with the key: nothing that is still on its way with it counts.
    ended: bool,
    it: Option<Loaded>,
    read_at: Option<Instant>,
    is: Is,
    /// What the owner answered in the view just now, and what that was when it was over there.
    here: Option<Here>,
    was_here: Option<String>,
    /// Since when the view says nothing of it.
    away: Option<Instant>,
    /// The answer from here may have arrived, and another one is there. Said once.
    maybe: bool,
    /// Said once, beside Send.
    note: Option<String>,
    pictures: Vec<(String, Picture)>,
    typed: Option<Instant>,
    begun: bool,
    /// Another one for each answer: one that was taken back goes nowhere.
    turn: u64,
    /// The id of the last answer, for the view.
    way: Option<String>,
    /// What was answered from here, and when.
    said: Option<(String, Instant)>,
    /// That answer did not go.
    failed: bool,
    /// It may have arrived before the answer that is there now.
    unsure: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Is {
    #[default]
    Open,
    OnlyThere(String),
    Sending,
    /// It is tried again; whether it can still be taken back.
    Waiting(String, bool),
    Sent,
    /// It has an answer that stays; whether its assistant has read that.
    Answered(bool),
    /// The owner's answer in the view.
    There(String),
    Over(String),
}

impl Page {
    fn new(of: Of, turned: Arc<watch::Sender<()>>) -> Arc<Page> {
        Arc::new(Page {
            of: tokio::sync::Mutex::new(of),
            now: Mutex::default(),
            turned,
        })
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Now {
    fn on_its_way(&self) -> bool {
        matches!(self.is, Is::Sending | Is::Waiting(..))
    }

    /// Nothing that is asked for could change what the page says.
    fn is_last(&self) -> bool {
        match self.is {
            // One of a list can still be changed, until it is read.
            Is::Sent => !matches!(&self.it, Some(i) if matches!(i.to, To::List { .. })),
            Is::Answered(_) | Is::There(_) | Is::Over(_) => true,
            _ => false,
        }
    }

    /// What the view said is believed only for a while, once it says nothing more.
    fn gone_by(&mut self) {
        if self.away.is_some_and(|t| t.elapsed() >= AWAY) {
            let was = self.here.take().filter(|h| h.arrived);
            (self.was_here, self.away, self.read_at) = (was.map(|h| h.said), None, None);
        }
    }

    /// What was read of the question, while no answer is on its way.
    fn take(&mut self, read: Read) {
        let was = self.was_here.take();
        (self.is, self.it) = match (read, was) {
            (Read::Open(it), _) => (Is::Open, Some(*it)),
            (Read::OnlyThere(it, why), _) => (Is::OnlyThere(why), Some(*it)),
            (Read::Answered(it, read), _) => (Is::Answered(read), Some(*it)),
            (Read::Over(_), Some(said)) => (Is::There(said), self.it.take()),
            (Read::Over(why), None) => (Is::Over(why), self.it.take()),
        };
    }

    /// The answer that waits is not to go. Whether it can still be taken back.
    fn back(&mut self) -> bool {
        let can = matches!(self.is, Is::Waiting(_, true));
        if can {
            self.turn += 1;
            (self.is, self.read_at, self.said) = (Is::Open, None, None);
        }
        can
    }

    /// How it stands, as the page is told.
    fn stands(&self) -> serde_json::Value {
        let here = self.here.as_ref().filter(|_| self.takes_here());
        let here = here.map(|h| &h.said);
        let there = |said| json!({"state": "there", "said": question::visible(said)});
        let mut out = match (&self.is, here) {
            (_, Some(said)) | (Is::There(said), _) => there(said),
            (Is::Open, _) => json!({"state": "open"}),
            (Is::OnlyThere(why), _) => json!({"state": "terminal", "why": why}),
            (Is::Sending, _) => json!({"state": "sending"}),
            (Is::Waiting(why, back), _) => json!({"state": "waiting", "why": why, "back": back}),
            (Is::Sent, _) => json!({"state": "sent"}),
            (Is::Answered(read), _) => json!({"state": "answered", "read": read}),
            (Is::Over(why), _) => json!({"state": "over", "why": why}),
        };
        if self.is_last() {
            out["last"] = json!(true);
        }
        out
    }

    /// Whether an answer in the view is what there is to say.
    fn takes_here(&self) -> bool {
        matches!(self.is, Is::Open | Is::OnlyThere(_))
    }

    /// What the page is told, with the question unless it `has` it.
    fn told(&mut self, has: Option<&str>) -> serde_json::Value {
        let mut out = self.stands();
        let ask = self.it.as_ref().map(|i| &i.ask);
        if let Some(ask) = ask.filter(|a| has != Some(&a.version)) {
            out["ask"] = json!(ask);
        }
        if let Some(note) = self.note.take() {
            out["note"] = json!(note);
        }
        if std::mem::take(&mut self.maybe) {
            out["maybe"] = json!(true);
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
    /// `dir` is the view's own folder. On the current runtime.
    pub fn new(
        client: Client,
        links: Links,
        listed: Listed,
        dir: PathBuf,
        tell: impl Fn(Tell) + Send + Sync + 'static,
    ) -> Pages {
        let rt = tokio::runtime::Handle::current();
        let old = dir.clone();
        rt.spawn_blocking(move || clear(&old));
        Pages(Arc::new(Inner {
            client,
            links,
            dir,
            rt,
            tell: Box::new(tell),
            listed,
            port: tokio::sync::OnceCell::new(),
            open: Mutex::default(),
            stacks: Mutex::default(),
        }))
    }

    fn say(&self, text: &str) {
        (self.0.tell)(Tell::Trouble(text.into()));
    }

    fn all(&self) -> MutexGuard<'_, HashMap<String, Arc<Tab>>> {
        self.0.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stacks(&self) -> MutexGuard<'_, HashMap<String, Vec<Waiting>>> {
        self.0.stacks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every question of every page.
    fn slots(&self) -> Vec<Arc<Page>> {
        self.all().values().flat_map(|t| t.pages()).collect()
    }

    /// Open the page of `of` in the browser, without waiting for it. Opened from the assistant's page of
    /// `list`, it goes on to what else waits there.
    pub fn open(&self, of: Of, list: Option<String>) {
        let pages = self.clone();
        self.0.rt.spawn(async move {
            let made = match pages.make(of, list).await {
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
                pages.say(why);
            }
        });
    }

    /// A page for `of`: its key, and its file.
    async fn make(&self, of: Of, list: Option<String>) -> std::io::Result<(String, PathBuf)> {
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
        let one = Tab::new(file.clone(), list, of);
        self.all().insert(hashed(&key), one.clone());
        // One that no page came up for ends.
        let (pages, its) = (Arc::downgrade(&self.0), hashed(&key));
        self.0.rt.spawn(async move {
            tokio::time::sleep(COMES_UP).await;
            let none = || {
                one.by
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_none()
            };
            if let Some(pages) = pages.upgrade().filter(|_| none()) {
                let pages = Pages(pages);
                if pages.all().remove(&its).is_none() {
                    return;
                }
                let _ = std::fs::remove_file(&one.file);
                pages.say("The question's page never came up in your browser: open it again.");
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
                Some(id) => {
                    let of = Of::Board {
                        session: at.1,
                        id: Some(id),
                    };
                    pages.open(of, None)
                }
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
        !self.slots().iter().any(used)
    }

    /// The view ends. Done when nothing is on its way.
    pub async fn end(&self) {
        while self.going() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Remove the files of pages that didn't come up: with the view they have nobody to call.
    pub fn tidy(&self) {
        let none = |t: &&Arc<Tab>| {
            t.by.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_none()
        };
        for t in self.all().values().filter(none) {
            let _ = std::fs::remove_file(&t.file);
        }
    }

    /// Whether [`Self::end`] has something to wait for.
    pub fn going(&self) -> bool {
        self.slots().iter().any(|p| p.now().on_its_way())
    }

    /// What the owner has answered in the view by now, and the fleet may not know yet: a page of such a
    /// question says so, and takes no other answer meanwhile.
    pub fn here(&self, all: impl FnOnce() -> Vec<Here>) {
        let open = self.slots();
        if open.is_empty() {
            return;
        }
        let all = all();
        for page in open {
            let mut n = page.now();
            n.away = None;
            let key = n.it.as_ref().and_then(Loaded::key);
            let its = |h: &&Here| key.as_ref().is_some_and(|(l, k)| h.is(*l, k));
            let here = all.iter().find(its).cloned();
            if here == n.here {
                continue;
            }
            // It is read again as soon as it is not that any more. One that was not used is nothing to show.
            let was = n.here.take().filter(|h| h.arrived);
            (n.was_here, n.read_at) = (was.map(|h| h.said), None);
            n.here = here;
            drop(n);
            page.turned.send_replace(());
        }
    }

    /// The view shows a session now, and says no more of what was answered in it until it is back.
    pub fn away(&self) {
        for page in self.slots() {
            let mut n = page.now();
            if n.here.is_some() {
                n.away.get_or_insert_with(Instant::now);
            }
        }
    }

    /// The owner takes the answer `id` back in the view. `false`: it goes just now.
    pub fn take_back(&self, id: &str) -> bool {
        let all = self.slots();
        let its = |p: &Arc<Page>| p.now().way.as_deref() == Some(id);
        // Without its page it goes nowhere any more.
        all.into_iter().find(its).is_none_or(|page| {
            let back = page.now().back();
            page.turned.send_replace(());
            back
        })
    }

    /// The fleet's sessions, if the view hears of them.
    fn listed(&self) -> Option<Arc<Snapshot>> {
        self.0.listed.borrow().clone()
    }

    /// Wait until the page has something else to say than `is`, at most [`EVERY`].
    async fn news(&self, tab: &Tab, has: &Has) -> anyhow::Result<()> {
        let (mut turned, mut listed) = (tab.turned.subscribe(), self.0.listed.clone());
        let until = tokio::time::Instant::now() + EVERY;
        let other = || {
            let mut version = None;
            let is = self.among(tab, |n| {
                version = n.it.as_ref().map(|i| i.ask.version.clone());
                n.stands()
            });
            has.is.as_ref() != Some(&is) || has.version != version
        };
        loop {
            if other() {
                return Ok(());
            }
            let page = &tab.current();
            // An earlier answer on a list may be read by now.
            if tab.list.is_some() {
                for earlier in tab.pages() {
                    let said = earlier.now().said.is_some();
                    if said && !Arc::ptr_eq(&earlier, page) {
                        let _ = self.refresh(&earlier, &|| false).await;
                    }
                }
            }
            self.refresh(page, &other).await?;
            if other() {
                return Ok(());
            }
            let now = tokio::time::Instant::now();
            let due = page.now().read_at.map(|t| (t + EVERY).into());
            let due = due.filter(|t| (now..until).contains(t));
            tokio::select! {
                _ = turned.changed() => {}
                Ok(()) = listed.changed() => {
                    let snap = listed.borrow_and_update().clone();
                    let mut n = page.now();
                    let over = |i: &Loaded| snap.is_some_and(|s| question::is_over(&s, &i.to));
                    if n.it.as_ref().is_some_and(over) {
                        n.read_at = None;
                    }
                }
                _ = tokio::time::sleep_until(due.unwrap_or(until)) => if due.is_none() {
                    return Ok(());
                },
            }
        }
    }

    /// Read the question again if that is due, unless an answer is on its way or there is something `unheard`:
    /// what is read could pass over that an answer arrived.
    async fn refresh(
        &self,
        page: &Page,
        unheard: &(dyn Fn() -> bool + Sync),
    ) -> anyhow::Result<()> {
        let mut of = page.of.lock().await;
        let due = {
            let mut n = page.now();
            n.gone_by();
            let done = n.ended || n.is_last() || n.on_its_way() || n.here.is_some();
            !done && !super::app::within(n.read_at, Instant::now(), EVERY)
        };
        if !due || unheard() {
            return Ok(());
        }
        let got = question::read(&self.0.client, &self.0.links, self.listed(), &mut of).await;
        let mut n = page.now();
        n.read_at = Some(Instant::now());
        match got {
            Ok(read) if !n.ended && !n.on_its_way() && n.here.is_none() => n.take(read),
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
            To::Dialog {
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

    /// The owner pressed Send: hand the answer over.
    fn answer(&self, page: &Arc<Page>, a: Answer) -> Result<(), (StatusCode, &'static str)> {
        let mut n = page.now();
        if n.ended {
            return Err((StatusCode::FORBIDDEN, ""));
        }
        if super::app::within(n.came_up, Instant::now(), SETTLED) {
            return Err((StatusCode::CONFLICT, "Not sent yet. Press Send again."));
        }
        if n.here.is_some() && n.takes_here() {
            return Err((
                StatusCode::CONFLICT,
                "Not sent: you answered it in pooltime view.",
            ));
        }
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
        n.is = Is::Sending;
        (n.said, n.failed, n.unsure) =
            (Some((says(&it, &a.answers), Instant::now())), false, false);
        let (pages, its, turn) = (self.clone(), page.clone(), n.turn);
        let way = Way::new(pictures.len());
        let goes = it.answer(&a.answers, &way);
        n.way = goes.as_ref().map(|g| g.id.clone());
        drop(n);
        page.turned.send_replace(());
        if let Some(goes) = goes {
            (self.0.tell)(Tell::Goes(goes));
        }
        self.0.rt.spawn(async move {
            let sent = pages.deliver(&its, turn, it, &a.answers, &pictures, way);
            if let Some(what) = sent.await {
                (pages.0.tell)(what);
            }
        });
        Ok(())
    }

    /// What the view is to be told of it in the end.
    async fn deliver(
        &self,
        page: &Page,
        turn: u64,
        mut it: Loaded,
        given: &[Given],
        pictures: &[Picture],
        mut way: Way,
    ) -> Option<Tell> {
        let wanted = || page.now().turn == turn;
        let id = it.answer(given, &way).map(|a| a.id);
        let tell = |what: fn(String) -> Tell| {
            if let Some(id) = &id {
                (self.0.tell)(what(id.clone()));
            }
        };
        // Whether this answer is still wanted, and then what it is now.
        let is = |change: &mut dyn FnMut(&mut Now)| {
            let mut n = page.now();
            let mine = n.turn == turn;
            if mine {
                change(&mut n);
                drop(n);
                page.turned.send_replace(());
            }
            mine
        };
        loop {
            let came = self.go(page, &mut it, given, pictures, &mut way, &wanted);
            let (next, rev) = match came.await {
                Ok(rev) => (Is::Sent, Some(rev)),
                Err(Stop::Unwanted) => break,
                Err(Stop::Now(read)) => {
                    let mut read = Some(*read);
                    // One that was tried may be what was read before the other came.
                    let maybe = way.tried.is_some();
                    is(&mut |n| {
                        n.is = Is::Open;
                        read.take().into_iter().for_each(|r| n.take(r));
                        (n.maybe, n.unsure) = (maybe, maybe);
                        n.note = Some(match maybe {
                            true => "Your answer from here may have arrived before what is there now. Look at it.".into(),
                            false => "Not sent: the question changed. Look at it again.".into(),
                        });
                    });
                    if maybe {
                        return it.answer(given, &way).map(Tell::Back);
                    }
                    break;
                }
                Err(Stop::Came(Came::Taken)) => (Is::Sent, Some(0)),
                Err(Stop::Came(Came::Over(why))) => {
                    (Is::Over(format!("Your answer was not used: {why}.")), None)
                }
                Err(Stop::Came(Came::Refused(why))) => {
                    is(&mut |n| {
                        n.note = Some(format!("Not sent: {why}"));
                        (n.is, n.read_at) = (Is::Open, None);
                    });
                    break;
                }
                Err(Stop::Came(Came::Later { maybe })) => {
                    if maybe {
                        way.tried.get_or_insert_with(Instant::now);
                    }
                    let (why, back) = match way.tried {
                        Some(_) => ("There was no reply, so it may be there already. It can't be taken back now.", false),
                        None => (
                            "Its session's machine or the fleet server doesn't answer. Keep pooltime view open.",
                            true,
                        ),
                    };
                    if !is(&mut |n| n.is = Is::Waiting(why.into(), back)) {
                        break;
                    }
                    tell(match back {
                        true => |id| Tell::Waits { id, back: true },
                        false => |id| Tell::Waits { id, back: false },
                    });
                    // Taken back, the view hears of it at once.
                    let mut turned = page.turned.subscribe();
                    let back = turned.wait_for(|_| !wanted());
                    let _ = tokio::time::timeout(AGAIN, back).await;
                    if !is(&mut |n| n.is = Is::Sending) {
                        break;
                    }
                    tell(|id| Tell::Again { id });
                    continue;
                }
            };
            // They are gone from here, whatever else becomes of the page.
            is(&mut |n| {
                (n.is, n.read_at) = (next.clone(), None);
                n.pictures.clear();
            });
            let Some(rev) = rev else { break };
            return Some(Tell::Arrived {
                who: it.ask.who.clone(),
                answer: it.answer(given, &way),
                rev,
            });
        }
        // Not one that was taken back.
        is(&mut |n| n.failed = true);
        it.answer(given, &way).map(Tell::Back)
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
    ) -> Result<u64, Stop> {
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
        // A list takes a later answer in the place of an earlier one: a try that comes after another answer
        // of the owner's is the earlier one.
        if matches!(it.to, To::List { .. }) {
            let mut of = page.of.lock().await;
            let read = question::read(&self.0.client, &self.0.links, self.listed(), &mut of).await;
            let read = match read {
                Ok(read) => Some(read),
                // The list is gone: the server says that of the answer too.
                Err(e) if retry::refused(&e).is_some_and(|r| r.status == 404) => None,
                Err(_) => return Err(Came::Later { maybe: true }.into()),
            };
            if let Some(Read::Open(new) | Read::Answered(new, _)) = &read {
                let had = new.ask.answer.as_ref();
                if had.is_some_and(|had| it.is_answer(given, way, had)) {
                    return Ok(new.rev);
                }
            }
            // The one that is there may say the same as before, and still be a later one.
            let same =
                |new: &Loaded| new.ask.version == it.ask.version && new.ask.answer == it.ask.answer;
            if let Some(read) = read.filter(|r| !matches!(r, Read::Open(new) if same(new))) {
                return Err(Stop::Now(Box::new(read)));
            }
        }
        Ok(it.send(&self.0.client, given, pictures, way).await?)
    }

    async fn same(&self, page: &Page, it: &mut Loaded) -> Result<(), Stop> {
        let mut of = page.of.lock().await;
        // Nobody compares once more what a message is about: its board is read where its session is now.
        let listed = self
            .listed()
            .filter(|_| !matches!(it.to, To::Message { .. }));
        match question::read(&self.0.client, &self.0.links, listed, &mut of).await {
            Ok(Read::Open(new)) if new.ask.version == it.ask.version => {
                *it = *new;
                Ok(())
            }
            Ok(read) => Err(Stop::Now(Box::new(read))),
            Err(_) => Err(Came::Later { maybe: false }.into()),
        }
    }
}

/// What `given` says of `it`, in short.
fn says(it: &Loaded, given: &[Given]) -> String {
    let one = |(g, q): (&Given, &question::One)| {
        let labels = g
            .picked
            .iter()
            .filter_map(|n| q.options.get(n.checked_sub(1)?));
        let mut all: Vec<&str> = labels.map(|o| o.label.as_str()).collect();
        all.push(g.words.trim());
        all.retain(|w| !w.is_empty());
        match all.is_empty() {
            true => "a picture".to_owned(),
            false => all.join(" — "),
        }
    };
    let all: Vec<String> = given.iter().zip(&it.ask.questions).map(one).collect();
    let all = question::visible(&all.join("; "));
    match all.chars().count() > 80 {
        true => format!("{}…", all.chars().take(80).collect::<String>()),
        false => all,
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

/// What the page knows when it asks.
#[derive(Deserialize)]
struct Has {
    #[serde(default)]
    typed: bool,
    version: Option<String>,
    /// How it stood when it asked last: without it nothing is waited for.
    is: Option<serde_json::Value>,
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
            Ok((_, tab)) if tab.current().now().ended => StatusCode::FORBIDDEN.into_response(),
            Ok((r, _)) => r,
            Err((status, why)) => (status, why).into_response(),
        },
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    };
    for (name, v) in [
        ("access-control-allow-origin", "null"),
        ("access-control-allow-methods", "POST"),
        (
            "access-control-allow-headers",
            "content-type, x-pooltime-key, x-pooltime-page, x-pooltime-step",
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
) -> Result<(Response, Arc<Tab>), Refusal> {
    let of = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let none = || (StatusCode::FORBIDDEN, String::new());
    let key = hashed(of(KEY).ok_or_else(none)?);
    let tab = pages.all().get(&key).cloned().ok_or_else(none)?;
    let who = of(WHO)
        .filter(|w| (8..=64).contains(&w.len()))
        .ok_or_else(none)?;
    let first = {
        let mut by = tab.by.lock().unwrap_or_else(PoisonError::into_inner);
        match &*by {
            Some(by) if by == who => false,
            None => {
                *by = Some(who.to_owned());
                tab.current().now().came_up = Some(Instant::now());
                true
            }
            // Two had the file: nothing that came with this key counts any more.
            Some(_) => {
                drop(by);
                let sent = tab.end();
                pages.all().remove(&key);
                pages.say(match sent {
                    true => "A question's page was opened twice, and an answer may be out: look at the question.",
                    false => "A question's page was opened twice, so it takes no answer: open it again.",
                });
                return Err(none());
            }
        }
    };
    if first {
        let file = tab.file.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(file)).await;
    }
    let step = of(STEP).and_then(|s| s.parse().ok()).unwrap_or(0);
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
    let done = told(pages, &tab, step, path, &body).await?;
    Ok((done, tab))
}

/// What a call to `path` gets, of a page that has its key.
async fn told(
    pages: &Pages,
    tab: &Tab,
    step: usize,
    path: &str,
    body: &bytes::Bytes,
) -> Result<Response, Refusal> {
    let bad = || (StatusCode::BAD_REQUEST, "That can't be read.".to_owned());
    // What is given goes to the question on the screen; the rest is about one that was there.
    let gone = || (StatusCode::NOT_FOUND, "that question is gone".to_owned());
    let moved = || {
        let why = "Not sent: the page has moved on. Look at it again.";
        (StatusCode::CONFLICT, why.to_owned())
    };
    let page = match path {
        "/answer" | "/picture" => tab.on_screen(step).ok_or_else(moved)?,
        "/shown" | "/drop" | "/back" => tab.page(step).ok_or_else(gone)?,
        _ => tab.current(),
    };
    let page = &page;
    // How the question on the screen stands, among the others.
    let now = |has: Option<&str>| axum::Json(pages.among(tab, |n| n.told(has))).into_response();
    match path {
        "/now" => {
            let has: Has = serde_json::from_slice(body).map_err(|_| bad())?;
            if has.typed && tab.on_screen(step).is_some() {
                page.now().typed = Some(Instant::now());
                pages.begun(page);
            }
            let wait = |e: anyhow::Error| (StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}"));
            match has.is {
                Some(_) => pages.news(tab, &has).await,
                None => pages.refresh(page, &|| false).await,
            }
            .map_err(wait)?;
            Ok(now(has.version.as_deref()))
        }
        "/next" => {
            #[derive(Deserialize)]
            struct How {
                #[serde(default)]
                skip: bool,
            }
            let how: How = serde_json::from_slice(body).map_err(|_| bad())?;
            pages.next(tab, step, how.skip).await;
            Ok(now(None))
        }
        "/go" => {
            #[derive(Deserialize)]
            struct Which {
                to: usize,
            }
            let w: Which = serde_json::from_slice(body).map_err(|_| bad())?;
            pages.show(tab, step, w.to).await;
            Ok(now(None))
        }
        "/shown" => {
            #[derive(Deserialize)]
            struct Which {
                n: usize,
            }
            let w: Which = serde_json::from_slice(body).map_err(|_| bad())?;
            let gone = || {
                (
                    StatusCode::NOT_FOUND,
                    "the session that has it is gone".to_owned(),
                )
            };
            let found = page.now().it.as_ref().and_then(|i| {
                let from = i.from.get(w.n)?.clone()?;
                Some((from, i.copies.clone()))
            });
            let ((machine, session, path), copy) = found.ok_or_else(gone)?;
            let kind = page::picture_kind(&path);
            let kind = kind.ok_or((StatusCode::NOT_FOUND, "it is no picture".to_owned()))?;
            let client = &pages.0.client;
            let got = match copy {
                Some((list, n)) => client.question_picture(&list, n, w.n + 1).await,
                None => {
                    let got = client.file(&machine, &path, Some(&session)).await;
                    got.map(|(bytes, _)| bytes)
                }
            };
            let bytes = got.map_err(|e| (StatusCode::NOT_FOUND, format!("{e:#}")))?;
            Ok(([(header::CONTENT_TYPE, kind)], bytes).into_response())
        }
        "/picture" => {
            let ext = ext(body).ok_or((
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
            n.pictures.push((
                id.clone(),
                Picture {
                    ext,
                    bytes: body.clone(),
                },
            ));
            Ok(axum::Json(json!({"id": id})).into_response())
        }
        "/drop" => {
            #[derive(Deserialize)]
            struct Which {
                id: String,
            }
            let w: Which = serde_json::from_slice(body).map_err(|_| bad())?;
            page.now().pictures.retain(|(id, _)| *id != w.id);
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        "/answer" => {
            let a: Answer = serde_json::from_slice(body).map_err(|_| bad())?;
            pages
                .answer(page, a)
                .map_err(|(s, why)| (s, why.to_owned()))?;
            let mut turned = page.turned.subscribe();
            let done = turned.wait_for(|_| page.now().is != Is::Sending);
            let _ = tokio::time::timeout(COMES_OF_IT, done).await;
            Ok(now(None))
        }
        "/back" => {
            page.now().back();
            let told = now(None);
            page.turned.send_replace(());
            Ok(told)
        }
        _ => Err((StatusCode::NOT_FOUND, String::new())),
    }
}
