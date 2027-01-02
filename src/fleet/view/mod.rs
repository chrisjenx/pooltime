//! The fleet view: a terminal copy of Claude Code's agent view over every machine's sessions.

pub mod allow;
pub mod app;
mod ask_page;
pub mod attach_pty;
mod begun;
mod clicks;
pub mod client;
pub mod clipboard;
pub mod coalesce;
mod crash;
mod ending;
pub mod escapes;
mod flags;
mod images;
pub mod input;
pub mod links;
mod machines;
pub mod marks;
mod mirror;
pub mod model;
mod newest;
pub mod news;
mod page;
pub mod pool;
pub mod presence;
pub mod relay;
pub mod relink;
#[cfg(test)]
mod relink_terms;
mod replies;
mod start;
#[cfg(test)]
mod testterm;
pub mod top_row;
pub mod ui;
pub mod upgrade;
mod wrapped;

use std::io::{self, Stdout, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyEventKind, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::style::Print;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen,
    LeaveAlternateScreen, SetTitle,
};
use crossterm::{cursor, execute};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use self::app::{Action, App};
use self::client::{Client, ViewConfig};
use self::model::RowId;
use self::upgrade::{Newer, Tasks};
use crate::config::Paths;
use crate::fleet::agent::AgentConfig;
use crate::fleet::list::levels::Area;
use crate::fleet::proto::{CommandResult, FleetSession, MachineInfo};
use crate::fleet::route;
use crate::util::now_ms;

pub use client::join;

const FRAME: Duration = Duration::from_millis(150);

type Term = Terminal<CrosstermBackend<Stdout>>;

enum Msg {
    /// The fleet's list came, and waits in [`newest`].
    Listed(newest::Arrived),
    /// The fleet's stream is down.
    Unlisted,
    /// `claude --version` on this machine.
    CcVersion(String),
    /// A newer pooltime release is out.
    Release(String),
    /// The installed pooltime changed: `Some` when it is newer than this one.
    Newer(Option<Newer>),
    /// The pool line's latest value.
    Pool(pool::Pool),
    /// The fleet answered a reorder sent for this session ([`coalesce`]); `error` says why
    /// it was refused.
    Placed {
        session_id: String,
        pin: bool,
        error: Option<String>,
    },
    /// What became of the reply `n` ([`App::reply_sent`]).
    Replied { n: u64, ended: replies::Ended },
    /// A change to this session was refused.
    Failed { session_id: String, text: String },
    /// The server has the dismissal of this session's flag that began at `since`; `error` says
    /// why it was refused.
    Dismissed {
        session_id: String,
        since: Option<u64>,
        error: Option<String>,
    },
    Done {
        text: String,
        error: bool,
        /// Machine and job of a new session to select once it is listed, and whether to open it.
        open: Option<(String, String, bool)>,
    },
    /// Files of a session's folder for the reply's `@` word `query` (none when they could not
    /// be listed).
    Files {
        session_id: String,
        query: String,
        files: Vec<String>,
    },
    /// What a session's permission prompts ask, for the one with this id, or why that couldn't be read.
    PromptRead {
        id: String,
        got: Result<Vec<crate::fleet::proto::PermissionPrompt>, String>,
    },
    /// What came of the owner's answer to a prompt of the session `name`.
    PromptAnswered {
        answer: allow::Answer,
        name: String,
        outcome: allow::Outcome,
    },
    /// Which assistants' lists there are, or why that is not known.
    Lists(Result<Vec<page::Head>, String>),
    /// The list with this id, as it is now.
    List(String, Box<Result<page::Read, page::NotRead>>),
    /// What came of an answer to a question on a list: the list's `rev` with it.
    ListAnswered(Box<page::Send>, anyhow::Result<u64>),
    /// What a session's dialog asks, by the ids of both, or why that couldn't be read.
    DialogRead {
        session: String,
        dialog: String,
        got: Result<Box<pooltime_plugin::Peek>, String>,
    },
    /// What a session wrote that waits without a dialog, or why that couldn't be read.
    NeedRead {
        key: page::Key,
        got: Result<Box<pooltime_plugin::Peek>, String>,
    },
    /// What came of words for an assistant.
    ListSaid {
        list: String,
        send_id: String,
        got: anyhow::Result<u64>,
        /// The words as they went, where pictures went with them.
        wrote: Option<String>,
    },
    /// What came of something else done on a list's page; none: it went well.
    ListTold(Option<String>),
    /// A request was said to be fine, or that no more.
    ListPressed {
        ask: page::PressAsk,
        got: anyhow::Result<u64>,
    },
    /// What they set was not taken; `area`: whose level it was.
    ListNotSet { area: Option<Area>, why: String },
    /// What came of the owner's word to the page of a set-up.
    SetupTold {
        list: String,
        ask: page::SetupAsk,
        got: anyhow::Result<u64>,
    },
    /// What came of something on the way to an assistant.
    Start(start::Came),
    /// From a question's page in the browser.
    Web(Box<ask_page::Tell>),
    /// The answer to the start `client_ref`: the new session, none when it did not start.
    Started {
        client_ref: String,
        text: String,
        error: bool,
        new: Option<Box<app::Started>>,
    },
}

/// The window's title in the list. A session gives the window its own.
const TITLE: &str = "pooltime view";
/// Has the terminal remember the window's title.
const KEEP_TITLE: &str = "\x1b[22;0t";
/// The title it remembered; none, in a terminal that remembers none.
const GIVE_TITLE_BACK: &str = "\x1b]0;\x07\x1b[23;0t";

/// Puts the terminal back however the loop ends.
struct Screen;

/// Whether the terminal takes the kitty keyboard protocol, so Shift+Enter can be told from Enter.
static KEYS_ENHANCED: AtomicBool = AtomicBool::new(false);

/// Ask the terminal to tell Shift+Enter from Enter (when it can), as Claude Code does.
fn enhance_keys(on: bool) {
    if !KEYS_ENHANCED.load(Ordering::Relaxed) {
        return;
    }
    let mut out = io::stdout();
    let _ = if on {
        execute!(
            out,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
    } else {
        execute!(out, PopKeyboardEnhancementFlags)
    };
}

impl Screen {
    /// The terminal is never dropped: [`Screen`] shows the cursor again, and a dropped one says
    /// on stderr that it could not, which panics when the window was closed.
    fn enter() -> anyhow::Result<(Screen, std::mem::ManuallyDrop<Term>)> {
        upgrade::note_terminal();
        enable_raw_mode()?;
        let mut out = io::stdout();
        let screen = Screen;
        // Entering it again would clear what the version before left up.
        let kept = upgrade::take_screen();
        if !kept {
            execute!(out, EnterAlternateScreen, Print(KEEP_TITLE))?;
        }
        execute!(out, SetTitle(TITLE))?;
        let enhanced = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false);
        KEYS_ENHANCED.store(enhanced, Ordering::Relaxed);
        if kept {
            // That version's, also when the terminal didn't answer this one, which asks for its own.
            execute!(out, PopKeyboardEnhancementFlags)?;
        }
        enhance_keys(true);
        execute!(
            out,
            EnableBracketedPaste,
            EnableMouseCapture,
            EnableFocusChange
        )?;
        let term = Terminal::new(CrosstermBackend::new(out))?;
        Ok((screen, std::mem::ManuallyDrop::new(term)))
    }
}

/// Everything the view set on the terminal, but its screen and raw mode.
fn reset_modes() {
    enhance_keys(false);
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        DisableFocusChange
    );
}

/// The terminal's lines as they were before the view.
fn leave_raw_mode() -> io::Result<()> {
    disable_raw_mode()?;
    // The view may have started on a terminal that was raw already ([`upgrade`]).
    upgrade::restore_terminal();
    Ok(())
}

impl Drop for Screen {
    fn drop(&mut self) {
        reset_modes();
        let _ = leave_raw_mode();
        let _ = execute!(
            io::stdout(),
            Print(GIVE_TITLE_BACK),
            LeaveAlternateScreen,
            cursor::Show
        );
    }
}

/// Run the interactive view until the user quits. `paths` is this machine's pooltime home,
/// whose daemon the header's pool line falls back to; `before` is what the view this one took the
/// place of left ([`upgrade::take`]). With `assistant` it opens on the way to one for this folder.
pub async fn run(
    cfg: ViewConfig,
    fleet_dir: &Path,
    paths: &Paths,
    profile: Profile,
    mut before: Option<upgrade::Handover>,
    assistant: bool,
) -> anyhow::Result<()> {
    if let Some(b) = before.as_mut().and_then(|h| h.presence.take()) {
        presence::go_on(b);
    }
    let client = Client::new(&cfg)?;
    let heartbeat = presence::spawn_heartbeat(client.clone());
    let asking = {
        let client = client.clone();
        tokio::spawn(async move { client.follow_route().await })
    };
    let (tx, rx) = channel::<Msg>();
    let pool_task = pool::enabled(fleet_dir).then(|| {
        let fleet = route::Http::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token, |b| b)
            .ok()
            .map(|http| {
                crate::cli::client::Client::via_fleet(&cfg.server, http, cfg.token.clone())
            });
        let sources = pool::Sources::new(fleet, Some(paths.clone()));
        let tx = tx.clone();
        tokio::spawn(pool::follow(sources, move |p| {
            let _ = tx.send(Msg::Pool(p));
        }))
    });
    let news = news::Board::default();
    let mut incoming = newest::Incoming::default();
    incoming.news = news.clone();
    let teller = tokio::spawn(news::tell(news.clone(), client.clone()));
    let newest = incoming.newest();
    // For the questions' pages, which go on while a session is open.
    let (to_pages, listed) = tokio::sync::watch::channel(None);
    let follower = {
        let (client, tx) = (client.clone(), tx.clone());
        tokio::spawn(async move {
            client
                .follow(|snap| {
                    to_pages.send_replace(snap.clone().map(std::sync::Arc::new));
                    let _ = tx.send(match snap {
                        Some(snap) => Msg::Listed(incoming.arrived(snap)),
                        None => Msg::Unlisted,
                    });
                })
                .await
        })
    };
    {
        let tx = tx.clone();
        let dir = profile.dir.clone();
        std::thread::spawn(move || {
            if let Some(v) = local_cc_version(dir.as_deref()) {
                let _ = tx.send(Msg::CcVersion(v));
            }
        });
    }
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            if let Ok(Some(v)) = crate::fleet::agent::update::newer_release().await {
                let _ = tx.send(Msg::Release(v.to_string()));
            }
        });
    }
    let mut app = App::new(AgentConfig::load(fleet_dir).ok().map(|c| c.machine));
    app.profile = profile.filter;
    app.news = news.clone();
    links::raise_open_files();
    app.links = links::serve(client.clone()).ok();
    app.pages = app.links.clone().map(|links| {
        let tx = std::sync::Mutex::new(tx.clone());
        let tell = move |what| {
            let tx = tx.lock().unwrap_or_else(|e| e.into_inner());
            let _ = tx.send(Msg::Web(Box::new(what)));
        };
        ask_page::Pages::new(client.clone(), links, listed, fleet_dir.to_path_buf(), tell)
    });
    // Copies of media earlier versions downloaded to open in the Mac's apps.
    std::thread::spawn(|| {
        let _ = std::fs::remove_dir_all(crate::config::Paths::resolve().home.join("opened"));
    });
    let state = ViewState::load(fleet_dir);
    app.place = state.place;
    app.start.hidden = state.set_up_hidden;
    // One that took another's place goes on where that was.
    app.start.open_first = assistant && before.is_none();
    if let Ok(dir) = std::env::current_dir() {
        app.here = crate::fleet::claude::prs::project_at(&dir);
        app.start.here = start::here(&dir);
    }
    ending::watch()?;
    crash::watch(&paths.logs);
    let restart = Restart {
        bin: {
            let tx = tx.clone();
            upgrade::watch(before.as_ref(), move |n| tx.send(Msg::Newer(n)).is_ok())
        },
        fleet_dir: fleet_dir.to_path_buf(),
        took_over: before.is_some(),
    };
    if let Some(h) = before {
        h.into_app(&mut app);
    }
    let last = client.clone();
    let tasks = Tasks::from(tokio::runtime::Handle::current());
    let res = tokio::task::spawn_blocking(move || {
        ui_loop(app, client, tasks, tx, (rx, newest), &restart)
    })
    .await;
    relay::drop_spares();
    let (end, res) = crash::explain(&paths.logs, res)?;
    // The screen is as it was before the view: what the server did not confirm is said here.
    // There may be no terminal left to say it on.
    for line in &end.unsent {
        let _ = writeln!(io::stderr(), "{line}");
    }
    teller.abort();
    news::tell_last(&news, &last).await;
    follower.abort();
    heartbeat.abort();
    asking.abort();
    if let Some(t) = pool_task {
        t.abort();
    }
    if let Some(line) = crash::behind(&paths.logs) {
        let _ = writeln!(io::stderr(), "{line}");
    }
    // Its terminal closed under an open session ends like one closed under the list.
    if let Err(e) = res.or_else(|e| if ending::ended() { Ok(()) } else { Err(e) }) {
        crash::failed(&paths.logs, &e);
        return Err(e);
    }
    ViewState {
        place: end.place,
        set_up_hidden: end.set_up_hidden,
    }
    .save(fleet_dir);
    Ok(())
}

/// What the view remembers between runs (`view-state.json`): where new sessions go.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct ViewState {
    /// ctrl+o's choice ([`App::place`]).
    #[serde(default)]
    place: Option<String>,
    /// The row that sets up an assistant isn't wanted on the list.
    #[serde(default)]
    set_up_hidden: bool,
}

impl ViewState {
    fn path(fleet_dir: &Path) -> std::path::PathBuf {
        fleet_dir.join("view-state.json")
    }

    fn load(fleet_dir: &Path) -> ViewState {
        std::fs::read(Self::path(fleet_dir))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, fleet_dir: &Path) {
        if let Ok(text) = serde_json::to_vec(self) {
            let _ = crate::fsutil::atomic_write(&Self::path(fleet_dir), &text, 0o600);
        }
    }
}

/// The profile the view starts on, and its settings dir on this machine when known.
pub struct Profile {
    pub filter: model::ProfileFilter,
    /// Where `claude --version` runs: this profile's settings dir; `None` is the default one.
    pub dir: Option<std::path::PathBuf>,
}

impl Profile {
    /// From `pooltime view`'s flags and the `CLAUDE_CONFIG_DIR` it was started with. The dir
    /// is the environment's when it names the filter's profile, else `home/.<id>` (`.claude`
    /// for `default`) when that exists; all profiles use the default dir.
    pub fn new(
        env_dir: Option<&std::ffi::OsStr>,
        flag: Option<&str>,
        all: bool,
        home: &Path,
    ) -> Profile {
        let filter = model::profile_filter(env_dir, flag, all, home);
        let dir = filter.id().and_then(|id| {
            let from_env = env_dir
                .filter(|d| !d.is_empty())
                .filter(|_| model::profile_filter(env_dir, None, false, home).id() == Some(id))
                .map(|d| expand_tilde(d, home));
            let named = if id == "default" {
                home.join(".claude")
            } else {
                home.join(format!(".{id}"))
            };
            from_env.or_else(|| named.is_dir().then_some(named))
        });
        Profile { filter, dir }
    }
}

fn expand_tilde(dir: &std::ffi::OsStr, home: &Path) -> std::path::PathBuf {
    let text = dir.to_string_lossy();
    match text.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if text == "~" => home.to_path_buf(),
        None => std::path::PathBuf::from(dir),
    }
}

/// The version `claude --version` prints (`2.1.333 (Claude Code)` gives `2.1.333`), run with
/// `dir` as its settings dir (`None`: the default one, never an inherited `CLAUDE_CONFIG_DIR`).
fn local_cc_version(dir: Option<&Path>) -> Option<String> {
    let mut cmd = std::process::Command::new("claude");
    cmd.arg("--version");
    match dir {
        Some(d) => cmd.env("CLAUDE_CONFIG_DIR", d),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    let out = cmd.output().ok()?;
    crate::fleet::agent::runner::parse_version(&String::from_utf8_lossy(&out.stdout))
}

/// Whether event `ev` is the owner at the keyboard (presence): keys, pastes, clicks, drags and
/// scrolls; a pointer only passing over the window is not.
fn is_input(ev: &Event) -> bool {
    match ev {
        Event::Key(_) | Event::Paste(_) => true,
        Event::Mouse(m) => m.kind != event::MouseEventKind::Moved,
        _ => false,
    }
}

/// The view until it is quit, or its terminal fails: either way what the owner dismissed
/// and is still held goes now, and what the server did not confirm is in the [`End`].
fn ui_loop(
    mut app: App,
    client: Client,
    rt: Tasks,
    tx: Sender<Msg>,
    rx: Inbox,
    restart: &Restart,
) -> (End, anyhow::Result<()>) {
    let mut places = coalesce::Coalescer::default();
    // The owner's answers, replies and dismissed flags on their way: the end waits for them.
    let mut answers: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    // Words for assistants.
    let mut said = page::Queue::default();
    let res = ui_turns(
        &mut app,
        &client,
        &rt,
        &tx,
        &rx,
        &mut places,
        &mut answers,
        &mut said,
        restart,
    );
    let now = Instant::now();
    // Reorders still waiting for the keys to stop go now, as do dismissals still held, and all get a moment to land.
    let mut sends: Vec<_> = places
        .flush()
        .into_iter()
        .map(|s| send_place(&rt, &client, &tx, s))
        .collect();
    sends.append(&mut answers);
    app.flags_quit();
    if let Some(left) = app.page_left(true) {
        sends.push(send_left(&rt, &client, left));
    }
    for s in app.answers_due(now, true, true) {
        sends.push(send_answer(&rt, &client, &tx, s));
    }
    for s in app.held_due(now, true) {
        sends.push(send_dismissal(&rt, &client, &tx, s));
    }
    if let Some(pages) = &app.pages {
        pages.tidy();
    }
    if let Some(pages) = app.pages.clone().filter(ask_page::Pages::going) {
        sends.push(rt.spawn(async move { pages.end().await }));
    }
    if !sends.is_empty() {
        let _ = rt.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(3),
                futures_util::future::join_all(sends),
            )
            .await
        });
    }
    let uploads = said.slow();
    if !uploads.is_empty() {
        ending::allow(UPLOADS_END);
        let _ = writeln!(io::stderr(), "Sending your picture to your assistant…");
        let _ = rt.block_on(async {
            tokio::time::timeout(UPLOADS_END, futures_util::future::join_all(uploads)).await
        });
    }
    // What came of them, for the lines printed once the screen is restored.
    drain(&mut app, &mut places, &rx, now);
    let end = End {
        place: app.place.clone(),
        set_up_hidden: app.start.hidden,
        unsent: [
            app.flags_unsent(),
            app.replies_unsent(),
            app.answers_unsent(),
            app.pages_unsent(),
        ]
        .concat(),
    };
    (end, res)
}

/// How long the end of the view waits for pictures on their way.
const UPLOADS_END: Duration = Duration::from_secs(60);

/// What starting the view again on a newer version takes ([`upgrade`]).
struct Restart {
    /// The path upgrades replace.
    bin: Option<std::path::PathBuf>,
    fleet_dir: std::path::PathBuf,
    /// This view was itself started that way.
    took_over: bool,
}

impl Restart {
    /// Start the installed version in this one's place if it is newer and can take over. Returns
    /// when there is nothing to start, or when it did not: then `app` says so.
    fn go(&self, app: &mut App) -> anyhow::Result<bool> {
        let (Some(bin), Some(Newer::Ready { version, print })) = (&self.bin, &app.newer) else {
            return Ok(false);
        };
        if !upgrade::terminal_known() {
            // The new version could not put the terminal back when it is quit.
            app.newer = Some(Newer::Reopen {
                version: version.clone(),
            });
            return Ok(false);
        }
        // Changed since: the watch asks the new file, and says so.
        if ending::ended() || event::poll(Duration::ZERO)? || !upgrade::unchanged(bin, print) {
            return Ok(false);
        }
        let mut state = ViewState::load(&self.fleet_dir);
        state.place = app.place.clone();
        state.set_up_hidden = app.start.hidden;
        state.save(&self.fleet_dir);
        relay::drop_spares();
        // The terminal stays raw, and goes on to mark pastes and Shift+Enter: what is typed until the
        // new version reads it is kept for that as it was meant.
        execute!(io::stdout(), DisableMouseCapture, DisableFocusChange)?;
        let version = version.clone();
        let e = upgrade::start(bin, &self.fleet_dir, &version, app.kept());
        relay::debug_log(&format!("could not start {version}: {e}"));
        execute!(io::stdout(), EnableMouseCapture, EnableFocusChange)?;
        app.newer = Some(Newer::Reopen { version });
        Ok(true)
    }
}

/// Whether the view can start itself again now, `quiet` after the owner's last key.
fn may_restart(app: &App, quiet: Duration, now: Instant) -> bool {
    quiet >= upgrade::STILL && app.settled(now)
}

#[allow(clippy::too_many_arguments)]
fn ui_turns(
    app: &mut App,
    client: &Client,
    rt: &Tasks,
    tx: &Sender<Msg>,
    rx: &Inbox,
    places: &mut coalesce::Coalescer,
    answers: &mut Vec<tokio::task::JoinHandle<()>>,
    said: &mut page::Queue,
    restart: &Restart,
) -> anyhow::Result<()> {
    let (_screen, mut term) = Screen::enter()?;
    let start = Instant::now();
    // Whether a session was open since the last turn, which took the spare for its machine.
    let mut spent = false;
    // Until when the frame of the version before stays up for the list to come.
    let mut kept = restart.took_over.then(|| start + upgrade::FRAME_KEPT);
    let mut last_input = start;
    // The links that the frame on the screen was given.
    let mut linked: Vec<ui::Link> = Vec::new();
    loop {
        let now = Instant::now();
        app.tick = (now.duration_since(start).as_millis() / FRAME.as_millis()) as u64;
        let mut hit = ui::Hit::default();
        let size = if kept.is_some_and(|until| !app.connected && now < until) {
            ratatui::layout::Rect::from((ratatui::layout::Position::ORIGIN, term.size()?))
        } else {
            let first = kept.take().is_some();
            if first {
                // The new frame takes the old one's place at once.
                io::stdout().write_all(relay::SYNC_BEGIN)?;
                execute!(io::stdout(), Clear(ClearType::All))?;
            }
            let mut drawn = term.draw(|f| hit = ui::render(f, app, now, now_ms()))?;
            if app.land(now) {
                drawn = term.draw(|f| hit = ui::render(f, app, now, now_ms()))?;
            }
            let size = drawn.area;
            // Cells are taken from the frame only where there is something to write again.
            let frame = (hit.links != linked || !linked.is_empty() || !hit.links.is_empty())
                .then(|| drawn.buffer.clone());
            if let Some(frame) = frame {
                paint_links(term.backend_mut(), &frame, &hit, &linked)?;
                linked.clone_from(&hit.links);
            }
            app.reading.drawn(&hit.news, Instant::now());
            app.page_shown(Instant::now());
            if first {
                io::stdout().write_all(relay::SYNC_END)?;
                io::stdout().flush()?;
            }
            size
        };
        app.page = hit.list_rows().saturating_sub(1).max(1);
        app.set_machines_overflow(hit.machines_overflow);
        app.width = size.width;
        let mut action = Action::None;
        let mut wait = if app.has_linked() {
            Duration::ZERO
        } else {
            let left = app.left_waits(Instant::now());
            left.map_or(FRAME, |left| left.min(FRAME))
        };
        // Whether an event since the frame may have moved what is on screen.
        let mut moved = false;
        while action == Action::None {
            match ending::input(wait)? {
                ending::Input::Ready => {}
                ending::Input::Quiet => break,
                ending::Input::Ended => return Ok(()),
            }
            wait = Duration::ZERO;
            let now = Instant::now();
            let ev = event::read()?;
            if is_input(&ev) {
                presence::touch();
                last_input = now;
            }
            action = act_on(app, ev, &mut hit, size, &mut moved, now);
        }
        app.begun.tell(app.answers_begun(), client, rt);
        let now = Instant::now();
        if action == Action::None {
            app.left_due(now);
        }
        // Before `drain`, which then takes in all that they had to say.
        let idle = rt.idle();
        if drain(app, places, rx, now) | std::mem::take(&mut spent) {
            warm_machines(app);
        }
        if let Some(pages) = &app.pages {
            pages.here(|| app.answered_here());
            if let Some((list, all)) = pages.goes_on().then(|| app.waiting_here()).flatten() {
                pages.waiting(&list, all);
            }
        }
        app.unreadable = client.unreadable();
        let quiet = now.duration_since(last_input);
        if action == Action::None && idle && places.is_idle() && may_restart(app, quiet, now) {
            spent = restart.go(app)?;
        }
        if let Some((session_id, query)) = app.files_wanted(now) {
            let (c, tx) = (client.clone(), tx.clone());
            rt.spawn(async move {
                let files = c.files(&session_id, &query).await.unwrap_or_else(|e| {
                    relay::debug_log(&format!("files for an @ mention: {e:#}"));
                    Vec::new()
                });
                let _ = tx.send(Msg::Files {
                    session_id,
                    query,
                    files,
                });
            });
        }

        if let Some((session_id, id)) = app.ask_wanted(now) {
            let (c, tx) = (client.clone(), tx.clone());
            rt.spawn(async move {
                let got = c
                    .prompts(&session_id)
                    .await
                    .map_err(|e| route::in_words(&e));
                let _ = tx.send(Msg::PromptRead { id, got });
            });
        }

        if let Some((session, dialog)) = app.dialog_wanted(now) {
            let (c, tx) = (client.clone(), tx.clone());
            rt.spawn(async move {
                let got = c.peek(&session, Some(0)).await;
                let got = got
                    .map(|(_, p)| Box::new(p))
                    .map_err(|e| route::in_words(&e));
                let _ = tx.send(Msg::DialogRead {
                    session,
                    dialog,
                    got,
                });
            });
        }

        if let Some(key) = app.need_wanted(now) {
            let (c, tx) = (client.clone(), tx.clone());
            rt.spawn(async move {
                let got = c.peek_shown(key.session().unwrap_or_default()).await;
                let got = got.map(Box::new).map_err(|e| route::in_words(&e));
                let _ = tx.send(Msg::NeedRead { key, got });
            });
        }

        while let Some(what) = app.start_wanted(now) {
            let (c, tx) = (client.clone(), tx.clone());
            let presses = !matches!(what, start::Do::Check { .. } | start::Do::Look { .. });
            let task = rt.spawn(async move {
                let _ = tx.send(Msg::Start(start::ask(&c, what).await));
            });
            // What they pressed is waited for when the view is quit.
            if presses {
                answers.push(task);
            }
        }

        if let Some(want) = app.lists_wanted(now) {
            let (c, tx) = (client.clone(), tx.clone());
            rt.spawn(async move {
                let _ = tx.send(match want {
                    page::Want::Heads => Msg::Lists(c.lists().await.map_err(|e| page_trouble(&e))),
                    page::Want::List(id) => {
                        let got = c.list(&id).await.map_err(|e| page::NotRead {
                            why: page_trouble(&e),
                            rev: None,
                        });
                        let read = got.and_then(|v| page::Read::of(&v, now_ms()));
                        Msg::List(id, Box::new(read))
                    }
                });
            });
        }
        if let Some(left) = app.page_left(false) {
            answers.push(send_left(rt, client, left));
        }

        // After `drain`: a session started while another was open is listed by now.
        if app.has_linked() {
            action = app.open_linked(now);
        }
        let mut attach = app.take_pending_attach(now);
        let action = match refuse_offline(&action, app) {
            None => action,
            Some(why) => {
                app.refused(action, why, now);
                Action::None
            }
        };
        match action {
            Action::None => {}
            Action::Quit => return Ok(()),
            // A moving session is not opened (typing into it as it winds down, or restarting
            // it once stopped, would split it): it opens on its new machine once there.
            Action::Attach(s) if app.wait_if_moving(&s, now) => {}
            Action::Attach(s) if s.offline_since.is_some() => app.wait_to_open(&s, now),
            Action::Attach(s) => attach = Some(s),
            Action::Dispatch {
                repo,
                subdir,
                name,
                prompt,
                machine,
                attach,
                images,
                client_ref,
                profile,
            } => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let asked = Instant::now();
                    let r = match clipboard::load(&images) {
                        Ok(images) => {
                            c.dispatch_placed(&client::NewSession {
                                repo: &repo,
                                subdir: subdir.as_deref(),
                                name: &name,
                                prompt: &prompt,
                                machine: machine.as_deref(),
                                attach,
                                images: &images,
                                client_ref: Some(&client_ref),
                                profile: profile.as_deref(),
                            })
                            .await
                        }
                        Err(e) => Err(e),
                    };
                    relay::debug_log(&format!(
                        "start {client_ref} answered after {:?}",
                        asked.elapsed()
                    ));
                    let _ = tx.send(started_msg(client_ref, r, attach));
                });
            }
            Action::Pin(s, pinned) => {
                let c = client.clone();
                let id = s.info.session_id.clone();
                spawn_change(
                    rt,
                    tx,
                    s,
                    "pin",
                    None,
                    async move { c.pin(&id, pinned).await },
                );
            }
            Action::Automated(s, on) => {
                let c = client.clone();
                let id = s.info.session_id.clone();
                spawn_change(rt, tx, s, "tag", None, async move {
                    c.set_automated(&id, on).await
                });
            }
            Action::Respawn(s) => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let name = s.info.name;
                    let r = c.session_action(&s.info.session_id, "respawn").await;
                    let (text, error) = match r {
                        Ok((_, r)) => (format!("{name}: {}", model::respawn_words(&r)), false),
                        Err(e) => (
                            format!("can't respawn {name}: {}", route::in_words(&e)),
                            true,
                        ),
                    };
                    let open = None;
                    let _ = tx.send(Msg::Done { text, error, open });
                });
            }
            Action::Rename(s, name) => {
                let c = client.clone();
                let id = s.info.session_id.clone();
                spawn_change(rt, tx, s, "rename", None, async move {
                    c.rename(&id, &name).await
                });
            }
            Action::Move { session, to } => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let name = session.info.name;
                    let msg = match c.move_session(&session.info.session_id, &to, false).await {
                        Ok(m) => Msg::Done {
                            text: format!("moving {name} to {}…", m.to),
                            error: false,
                            open: None,
                        },
                        Err(e) => Msg::Done {
                            text: format!("can't move {name}: {}", route::in_words(&e)),
                            error: true,
                            open: None,
                        },
                    };
                    let _ = tx.send(msg);
                });
            }
            Action::AbortMove { session, move_id } => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let name = session.info.name;
                    let msg = match c.abort_move(&move_id).await {
                        Ok(_) => Msg::Done {
                            text: format!("aborting the move of {name}"),
                            error: false,
                            open: None,
                        },
                        Err(e) => Msg::Done {
                            text: format!(
                                "can't abort the move of {name}: {}",
                                route::in_words(&e)
                            ),
                            error: true,
                            open: None,
                        },
                    };
                    let _ = tx.send(msg);
                });
            }
            // Shown at once; sent once the keys stop ([`coalesce`]).
            Action::Reorder(changes) => places.reorder(changes, now),
            Action::MovePin(s, to) => places.move_pin(s, to, now),
            Action::Prompt(answer, name) => {
                let (c, tx) = (client.clone(), tx.clone());
                // Waited for when the view is quit.
                answers.push(rt.spawn(async move {
                    let outcome = c.answer_prompt(&answer).await;
                    let _ = tx.send(Msg::PromptAnswered {
                        answer,
                        name,
                        outcome,
                    });
                }));
            }
            Action::Reply(s, text, images, plan) => {
                let (c, tx) = (client.clone(), tx.clone());
                let n = app.reply_sent(&s, &text, &images);
                // Waited for when the view is quit.
                answers.push(rt.spawn(async move {
                    let id = &s.info.session_id;
                    let r = match clipboard::load(&images) {
                        Ok(images) => c.reply(id, &text, &images, plan.as_deref()).await,
                        Err(e) => Err(e),
                    };
                    let ended = reply_end(&s.info.name, r);
                    let _ = tx.send(Msg::Replied { n, ended });
                }));
            }
            Action::Page(page::Do::Say {
                list,
                text,
                send_id,
                about,
                missing,
                pictures,
            }) => {
                let (c, tx) = (client.clone(), tx.clone());
                let has = pictures.is_some();
                let its = list.clone();
                answers.extend(said.push(rt, &its, has, async move {
                    let text = match &pictures {
                        Some(with) => page::compose(&c, &text, with).await,
                        None => Ok(text),
                    };
                    let (got, wrote) = match text {
                        Ok(text) => {
                            let got = c.list_say(&list, &text, &send_id, about, missing).await;
                            (got, pictures.map(|_| text))
                        }
                        Err(e) => (Err(e.into()), None),
                    };
                    let _ = tx.send(Msg::ListSaid {
                        list,
                        send_id,
                        got,
                        wrote,
                    });
                }));
            }
            Action::Page(page::Do::Press(ask)) => answers.push(send_press(rt, client, tx, ask)),
            Action::Page(page::Do::Drop { list, request }) => {
                let (c, tx) = (client.clone(), tx.clone());
                answers.push(rt.spawn(async move {
                    let got = c.list_drop(&list, request).await;
                    let why = got
                        .err()
                        .map(|e| format!("Not dropped: {}.", route::in_words(&e)));
                    let _ = tx.send(Msg::ListTold(why));
                }));
            }
            Action::Page(page::Do::Set {
                list,
                what,
                body,
                not,
            }) => {
                let (c, tx) = (client.clone(), tx.clone());
                answers.push(rt.spawn(async move {
                    let area = Area::deserialize(&body["area"]).ok();
                    let area = area.filter(|_| what == "levels");
                    let got = c.list_change(&list, &what, body).await;
                    let _ = tx.send(match got {
                        Ok(_) => Msg::ListTold(None),
                        Err(e) => {
                            let why = format!("{not}: {}.", route::in_words(&e));
                            Msg::ListNotSet { area, why }
                        }
                    });
                }));
            }
            Action::Page(page::Do::Setup { list, ask }) => {
                let (c, tx) = (client.clone(), tx.clone());
                answers.push(rt.spawn(async move {
                    let got = c.setup_say(&list, &ask).await;
                    let _ = tx.send(Msg::SetupTold { list, ask, got });
                }));
            }
            Action::Page(page::Do::Pictures(show)) => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let _ = tx.send(Msg::ListTold(page::open_pictures(&c, show).await.err()));
                });
            }
            Action::Answer(of) => match &app.pages {
                Some(pages) => pages.open(of, app.page_list()),
                None => app.set_status("The question's page can't be opened here.", true, now),
            },
            Action::Page(page::Do::Copy(n, text)) => match clipboard::copy(&text) {
                Some(sure) => app.page_copied(n, sure, now_ms()),
                None => app.page_told(Some("It could not be copied here.".into()), now),
            },
            Action::OpenUrl(url) if !links::shows_here(&url) => {
                app.set_status("not opened: that file could run something", true, now);
            }
            Action::OpenUrl(url) => {
                if !crate::cli::client::open_browser(&url) {
                    app.set_status(format!("could not open {url}"), true, now);
                }
            }
            Action::PasteImage => match clipboard::read_image(&clipboard::dir()) {
                Some(path) => app.add_image(path, now),
                None => app.set_status("no image on the clipboard", true, now),
            },
            Action::Stop(s) => {
                let c = client.clone();
                let id = s.info.session_id.clone();
                spawn_change(rt, tx, s, "stop", None, async move {
                    c.session_action(&id, "stop").await
                });
            }
            Action::Remove(sessions) => {
                for s in sessions {
                    let c = client.clone();
                    let id = s.info.session_id.clone();
                    spawn_change(rt, tx, s, "remove", None, async move {
                        c.session_action(&id, "remove").await
                    });
                }
            }
        }
        let now = Instant::now();
        for send in places.due(now) {
            app.hold_place(send.session_id(), now);
            send_place(rt, client, tx, send);
        }
        // What was held long enough, and all of it when a session opens.
        for s in app.held_due(now, attach.is_some()) {
            answers.push(send_dismissal(rt, client, tx, s));
        }
        app.answers_leave(now);
        app.fine_leaves(now);
        for ask in app.presses_due(now) {
            answers.push(send_press(rt, client, tx, ask));
        }
        for s in app.answers_due(now, attach.is_some(), false) {
            answers.push(send_answer(rt, client, tx, s));
        }
        answers.retain(|h| !h.is_finished());
        if let Some(s) = attach {
            // A page in the browser hears nothing of this view while a session has the screen.
            if let Some(pages) = &app.pages {
                pages.here(|| app.answered_here());
                pages.away();
            }
            let chat = app.chat(&s);
            let reads = chat.as_ref().map(|c| rt.spawn(c.follow(client.clone())));
            let end = away(app, |app| {
                attach_session(&mut term, app, &s, chat.map(|c| (c, &rx.1)))
            });
            if let Some(r) = reads {
                r.abort();
            }
            end?;
            spent = true;
            last_input = Instant::now();
        }
    }
}

/// `other` has the screen meanwhile, however it ends: nobody looked at the list and what is beside it.
fn away<T>(app: &mut App, other: impl FnOnce(&mut App) -> T) -> T {
    let end = other(app);
    app.ask_unseen();
    end
}

/// What `ev` does on the page last drawn as `hit` in `size`; `moved`: whether an event since may
/// have moved what is on screen. Nothing typed or clicked acts on the list while a linked
/// session is about to open ([`App::has_linked`]).
fn act_on(
    app: &mut App,
    ev: Event,
    hit: &mut ui::Hit,
    size: ratatui::layout::Rect,
    moved: &mut bool,
    now: Instant,
) -> Action {
    let key = matches!(&ev, Event::Key(k) if k.kind != KeyEventKind::Release);
    if key || matches!(ev, Event::Paste(_)) {
        app.news_key(now);
    }
    match ev {
        Event::Key(k) if k.kind == KeyEventKind::Release => Action::None,
        Event::Key(_) | Event::Paste(_) | Event::Mouse(_) if app.has_linked() => Action::None,
        Event::Key(k) => {
            *moved = true;
            app.handle_key(k, now)
        }
        Event::Paste(text) => {
            *moved = true;
            app.paste(&text, now)
        }
        Event::Mouse(m) => {
            if std::mem::take(moved) {
                *hit = ui::hit(app, size, now, now_ms());
            }
            // Hovering only shades a row; anything else may scroll the list.
            *moved = m.kind != event::MouseEventKind::Moved;
            app.handle_mouse(m.kind, hit.at(m.column, m.row), now)
        }
        Event::FocusGained => {
            presence::set_focus(Some(true));
            app.reading.focus(true);
            Action::None
        }
        Event::FocusLost => {
            presence::set_focus(Some(false));
            app.reading.focus(false);
            Action::None
        }
        _ => Action::None,
    }
}

/// Why `action` can't be done, if it would act on a session whose machine is offline.
fn refuse_offline(action: &Action, app: &App) -> Option<String> {
    let offline = |s: &&FleetSession| s.offline_since.is_some();
    let row = match action {
        Action::Stop(s)
        | Action::Pin(s, _)
        | Action::Respawn(s)
        | Action::Rename(s, _)
        | Action::Automated(s, _)
        | Action::MovePin(s, _)
        | Action::Reply(s, _, _, _) => Some(s).filter(offline),
        Action::Move { session, .. } | Action::AbortMove { session, .. } => {
            Some(session).filter(offline)
        }
        // The server removes it once its machine is back.
        Action::Remove(_) if app.can_remove_away() => None,
        Action::Remove(all) => all.iter().find(offline),
        Action::Reorder(all) => all.iter().map(|(s, _)| s).find(offline),
        _ => None,
    };
    row.and_then(|s| model::offline_refusal(s, &app.snap, app.local_machine()))
}

/// How the view ended: what it remembers, and a line for each dismissal and reply of the owner's
/// that the server did not confirm.
struct End {
    place: Option<String>,
    set_up_hidden: bool,
    unsent: Vec<String>,
}

/// Dismiss the flag that `s` shows; what comes of it is a [`Msg::Dismissed`].
fn send_dismissal(
    rt: &Tasks,
    client: &Client,
    tx: &Sender<Msg>,
    s: FleetSession,
) -> tokio::task::JoinHandle<()> {
    let (c, tx) = (client.clone(), tx.clone());
    let session_id = s.info.session_id;
    let since = s.info.needs_you.map(|f| f.since);
    rt.spawn(async move {
        let error = match c.dismiss_flag(&session_id, since).await {
            Ok((_, r)) if r.ok => None,
            Ok((m, r)) => Some(r.error.unwrap_or_else(|| format!("{m} refused it"))),
            Err(e) => Some(route::in_words(&e)),
        };
        let _ = tx.send(Msg::Dismissed {
            session_id,
            since,
            error,
        });
    })
}

/// What they said of a finished request; what comes of it is a [`Msg::ListPressed`].
fn send_press(
    rt: &Tasks,
    client: &Client,
    tx: &Sender<Msg>,
    ask: page::PressAsk,
) -> tokio::task::JoinHandle<()> {
    let (c, tx) = (client.clone(), tx.clone());
    rt.spawn(async move {
        let (list, what, body) = ask.call();
        let got = c.list_change(list, &what, body).await;
        let _ = tx.send(Msg::ListPressed { ask, got });
    })
}

/// Hand an answer over once it was held for its time; what comes of it is a [`Msg::ListAnswered`].
fn send_answer(
    rt: &Tasks,
    client: &Client,
    tx: &Sender<Msg>,
    mut s: page::Send,
) -> tokio::task::JoinHandle<()> {
    let (c, tx) = (client.clone(), tx.clone());
    rt.spawn(async move {
        let mut go = s.go.clone();
        let due = tokio::time::Instant::from_std(s.due);
        let said = go.wait_for(|g| matches!(g, page::Go::Now | page::Go::Stop));
        let _ = tokio::time::timeout_at(due, async {
            if said.await.is_err() {
                std::future::pending::<()>().await;
            }
        })
        .await;
        if *go.borrow() == page::Go::Stop {
            return;
        }
        let got = loop {
            let asked = Instant::now();
            let (got, again) = match &s.reply {
                None => {
                    let got = c.list_answer(&s).await;
                    let again = got.as_ref().is_err_and(|e| page::not_taken(e).is_none());
                    let maybe = got.as_ref().err().and_then(page::tried_again);
                    if maybe == Some(true) && matches!(s.key, page::Key::Change(_)) {
                        s.tried.get_or_insert(asked);
                    }
                    (got, again)
                }
                Some(reply) => {
                    let got = c.answer_session(reply, s.tried.map(|t| t.elapsed())).await;
                    let maybe = got.as_ref().err().and_then(page::tried_again);
                    if maybe == Some(true) {
                        s.tried.get_or_insert(asked);
                    }
                    (got.map(|()| 0), maybe.is_some())
                }
            };
            if !again || *go.borrow_and_update() != page::Go::Alone {
                break got;
            }
            // Nobody sees that it waits: a session is open over the page.
            if let Ok(Err(_)) = tokio::time::timeout(page::AGAIN, go.changed()).await {
                break got;
            }
        };
        let _ = tx.send(Msg::ListAnswered(Box::new(s), got));
    })
}

/// Say that the owner left a list's page. Not said again: what they saw is only new to them longer.
fn send_left(rt: &Tasks, client: &Client, left: page::Left) -> tokio::task::JoinHandle<()> {
    let c = client.clone();
    rt.spawn(async move {
        if let Err(e) = c.list_left(&left).await {
            relay::debug_log(&format!("a list's page was left: {e:#}"));
        }
    })
}

/// Why a list could not be read, for its page.
fn page_trouble(e: &anyhow::Error) -> String {
    match crate::fleet::retry::refused(e) {
        Some(r) => format!("The list can't be read: {}.", r.message),
        None => "The fleet server doesn't answer.".into(),
    }
}

/// Send one reorder; its answer comes back as [`Msg::Placed`].
fn send_place(
    rt: &Tasks,
    client: &Client,
    tx: &Sender<Msg>,
    send: coalesce::Send,
) -> tokio::task::JoinHandle<()> {
    let (c, tx) = (client.clone(), tx.clone());
    rt.spawn(async move {
        let (session_id, pin, r) = match send {
            coalesce::Send::Order(s, order) => {
                let r = c.set_order(&s.info.session_id, order).await;
                (s.info.session_id, false, r)
            }
            coalesce::Send::Pin(s, to) => {
                let r = c.move_pin(&s.info.session_id, to).await;
                (s.info.session_id, true, r)
            }
        };
        let error = match finished("reorder", r, |_, _| (String::new(), None)) {
            Msg::Done {
                text, error: true, ..
            } => Some(text),
            _ => None,
        };
        let _ = tx.send(Msg::Placed {
            session_id,
            pin,
            error,
        });
    })
}

/// The message for the answer to the start `client_ref`.
fn started_msg(
    client_ref: String,
    r: anyhow::Result<(
        String,
        CommandResult,
        Option<crate::fleet::proto::Placement>,
    )>,
    attach: bool,
) -> Msg {
    let mut new = None;
    let (r, placement) = match r {
        Ok((m, res, p)) => (Ok((m, res)), p),
        Err(e) => (Err(e), None),
    };
    let done = finished("start a session", r, |m, res| {
        new = res.job_id.clone().map(|job_id| app::Started {
            machine: m.to_owned(),
            session_id: res.session_id.clone(),
            // Only a row that is this job's, from a newer agent through a newer server.
            row: res
                .session
                .clone()
                .filter(|s| {
                    s.job_id == job_id
                        && !s.session_id.is_empty()
                        && res
                            .session_id
                            .as_deref()
                            .is_none_or(|id| id == s.session_id)
                })
                .map(|info| FleetSession {
                    machine: m.to_owned(),
                    info,
                    offline_since: None,
                    placement: placement.clone(),
                }),
            job_id,
            attach,
        });
        (started_text(m, placement.as_ref()), None)
    });
    let Msg::Done { text, error, .. } = done else {
        unreachable!("finished answers Done")
    };
    Msg::Started {
        client_ref,
        text,
        error,
        new: new.filter(|_| !error).map(Box::new),
    }
}

/// The status line after a start: where it went, and why when the server said.
fn started_text(machine: &str, placement: Option<&crate::fleet::proto::Placement>) -> String {
    match placement {
        Some(p) if !p.summary.is_empty() => match &p.warning {
            Some(w) => format!("started on {} (warning: {w})", p.summary),
            None => format!("started on {}", p.summary),
        },
        _ => format!("started on {machine}"),
    }
}

fn finished(
    what: &str,
    r: anyhow::Result<(String, CommandResult)>,
    ok: impl FnOnce(&str, &CommandResult) -> (String, Option<(String, String, bool)>),
) -> Msg {
    match r {
        Ok((m, res)) if res.ok => {
            let (text, open) = ok(&m, &res);
            Msg::Done {
                text,
                error: false,
                open,
            }
        }
        Ok((m, res)) => Msg::Done {
            text: format!(
                "could not {what} on {m}: {}",
                res.error.unwrap_or_else(|| "refused".into())
            ),
            error: true,
            open: None,
        },
        Err(e) => Msg::Done {
            text: format!("could not {what}: {}", route::in_words(&e)),
            error: true,
            open: None,
        },
    }
}

/// What became of a reply to the session `name`.
fn reply_end(name: &str, r: anyhow::Result<(String, CommandResult)>) -> replies::Ended {
    use crate::fleet::claude::{actions::REPLY_QUEUED, reply::REPLY_UNSURE};
    use crate::fleet::proto::{AT_PROMPT, INTERRUPTED};
    use replies::Ended;
    let maybe = |why: &str| Ended::Back(format!("{name} may have your reply already: {why}"));
    let no = |why: &str| Ended::Back(format!("not sent to {name}: {why}"));
    match r {
        // Its machine has it: sent again, it would be there twice. Only the session doesn't yet.
        Ok((_, CommandResult { error: Some(e), .. })) if e.contains(REPLY_QUEUED) => {
            Ended::Arrived(format!("{name}: {e}"), true)
        }
        Ok((_, r)) if r.ok => Ended::Arrived(format!("sent to {name}"), false),
        Ok((_, r)) => match r.error.as_deref().unwrap_or("refused") {
            e if e.contains(AT_PROMPT) => {
                Ended::Back(format!("not sent: a permission prompt came up in {name}"))
            }
            e if [REPLY_UNSURE, INTERRUPTED].iter().any(|w| e.contains(w)) => maybe(e),
            e => no(e),
        },
        Err(e) if may_have_arrived(&e) => maybe(&route::in_words(&e)),
        Err(e) => no(&route::in_words(&e)),
    }
}

/// Whether what a request that failed with `e` asked for may have been done.
fn may_have_arrived(e: &anyhow::Error) -> bool {
    if let Some(r) = crate::fleet::retry::refused(e) {
        return r.status.is_server_error();
    }
    // An answer that can't be read is one.
    route::transport(e).any(|e| !e.is_connect() && !e.is_builder())
        || e.chain().any(|c| c.is::<serde_json::Error>())
}

/// Send one session change; a refusal puts the session back as the fleet has it. Success is
/// silent (the list already shows it) unless `done` says what to report.
fn spawn_change(
    rt: &Tasks,
    tx: &Sender<Msg>,
    s: FleetSession,
    what: &'static str,
    done: Option<String>,
    call: impl std::future::Future<Output = anyhow::Result<(String, CommandResult)>> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    let tx = tx.clone();
    rt.spawn(async move {
        let r = call.await;
        // A removal that waits for the session's machine says so.
        let done = done.or_else(|| {
            let note = r.as_ref().ok()?.1.note.as_deref()?;
            Some(format!("{}: {note}", s.info.name))
        });
        let msg = finished(what, r, |_, _| (done.clone().unwrap_or_default(), None));
        let msg = match msg {
            Msg::Done {
                text, error: true, ..
            } => Msg::Failed {
                session_id: s.info.session_id,
                text,
            },
            Msg::Done { .. } if done.is_none() => return,
            ok => ok,
        };
        let _ = tx.send(msg);
    })
}

/// Make each PR number and file reference on screen an OSC 8 hyperlink by writing it again over
/// itself (ratatui has no hyperlinks of its own); the cursor is left where the frame put it.
///
/// `frame` is what was drawn, and `before` the links of the frame before: ratatui writes only the
/// cells that look different, so one that had a link would keep it. On an assistant's page the
/// cells are written as the frame has them, in every look that a row there has.
fn paint_links<W: Write>(
    backend: &mut CrosstermBackend<W>,
    frame: &Buffer,
    hit: &ui::Hit,
    before: &[ui::Link],
) -> io::Result<()> {
    use crossterm::style::{Attribute, Print, ResetColor, SetAttribute, SetForegroundColor};
    let links = &hit.links;
    if links.is_empty() && before.is_empty() {
        return Ok(());
    }
    // The cells of a link, each with where it is, but for the second halves of wide ones.
    let cells = |l: &ui::Link| {
        let mut x = l.x;
        // From the start of a wide character whose second half this is: writing that half's
        // blank would wipe it off the screen.
        let left = x.checked_sub(1).and_then(|left| frame.cell((left, l.y)));
        if left.is_some_and(|c| c.symbol().width() > 1) {
            x -= 1;
        }
        let end = l.x.saturating_add(ui::cols(&l.text) as u16);
        let mut out = Vec::new();
        while x < end {
            let Some(cell) = frame.cell((x, l.y)) else {
                break;
            };
            out.push((x, l.y, cell));
            x = x.saturating_add((cell.symbol().width() as u16).max(1));
        }
        out
    };
    crossterm::queue!(backend, cursor::SavePosition)?;
    for l in before.iter().filter(|l| !links.contains(l)) {
        backend.draw(cells(l).into_iter())?;
    }
    // Only links [`ui::safe_url`] passed and ones the view made ([`links::refs`]: percent-encoded,
    // text without controls) are listed: an agent's URL can't carry escapes here.
    for l in links {
        // The same `id` on each row of one broken over rows: the terminal takes them for one.
        let id = links.iter().position(|o| o.url == l.url).unwrap_or(0);
        let open = format!("\x1b]8;id=pt{id};{}\x1b\\", l.url);
        if hit.on_page() {
            crossterm::queue!(backend, Print(open))?;
            backend.draw(cells(l).into_iter())?;
            crossterm::queue!(backend, Print("\x1b]8;;\x1b\\"))?;
            continue;
        }
        crossterm::queue!(backend, cursor::MoveTo(l.x, l.y))?;
        if let Some(ratatui::style::Color::Rgb(r, g, b)) = l.fg {
            crossterm::queue!(
                backend,
                SetForegroundColor(crossterm::style::Color::Rgb { r, g, b })
            )?;
        }
        if l.bold {
            crossterm::queue!(backend, SetAttribute(Attribute::Bold))?;
        }
        crossterm::queue!(
            backend,
            Print(format!("{open}{}\x1b]8;;\x1b\\", l.text)),
            SetAttribute(Attribute::Reset),
            ResetColor
        )?;
    }
    crossterm::queue!(backend, cursor::RestorePosition)?;
    Write::flush(backend)
}

/// What waits for the view's loop, and the list that [`Msg::Listed`] announces.
type Inbox = (Receiver<Msg>, newest::Newest);

/// Take in all that waits. Whether the fleet's list is a new one.
fn drain(app: &mut App, places: &mut coalesce::Coalescer, rx: &Inbox, now: Instant) -> bool {
    let (rx, newest) = rx;
    let mut listed = false;
    while let Ok(m) = rx.try_recv() {
        match m {
            Msg::Listed(arrived) => {
                app.connected = true;
                app.sessions_passed(&arrived.gone, now);
                if let Some(s) = newest.take(&arrived) {
                    app.set_snapshot(s);
                    listed = true;
                }
            }
            Msg::Unlisted => app.connected = false,
            Msg::CcVersion(v) => app.local_cc = Some(v),
            Msg::Newer(n) => app.newer = n,
            Msg::Pool(p) => app.pool = Some(p),
            Msg::Release(v) => app.set_status(
                format!("pooltime {v} is out: run `pooltime update`"),
                false,
                Instant::now(),
            ),
            Msg::Placed {
                session_id,
                pin,
                error,
            } => {
                let ok = error.is_none();
                let dropped = if pin {
                    places.pin_done(ok)
                } else {
                    places.order_done(&session_id, ok);
                    Vec::new()
                };
                if let Some(text) = error {
                    let all = std::iter::once(&session_id).chain(&dropped);
                    app.change_refused(all, text, now);
                }
            }
            Msg::Replied { n, ended } => app.reply_ended(n, ended, now),
            Msg::Failed { session_id, text } => {
                app.change_refused([&session_id], text, now);
            }
            Msg::Dismissed {
                session_id,
                since,
                error,
            } => app.dismiss_answered(&session_id, since, error, now),
            Msg::Done { text, error, open } => {
                app.set_status(text, error, now);
                match open {
                    Some((machine, job, true)) => app.attach_when_listed(machine, job, now),
                    Some((machine, job, false)) => app.select_when_listed(machine, job, now),
                    None => {}
                }
            }
            Msg::Files {
                session_id,
                query,
                files,
            } => app.files_answered(session_id, query, files),
            Msg::PromptRead { id, got } => app.ask_read(&id, got, now),
            Msg::PromptAnswered {
                answer,
                name,
                outcome,
            } => app.ask_answered(&answer, &name, outcome, now),
            Msg::Lists(got) => app.lists_came(got, now),
            Msg::List(id, got) => app.list_came(&id, *got, now),
            Msg::ListAnswered(s, got) => app.answer_sent(&s, got, now),
            Msg::DialogRead {
                session,
                dialog,
                got,
            } => app.dialog_read(&session, &dialog, got.map(|p| *p), now),
            Msg::NeedRead { key, got } => app.need_read(&key, got.map(|p| *p), now),
            Msg::ListSaid {
                list,
                send_id,
                got,
                wrote,
            } => {
                if let Some(text) = wrote {
                    app.said_wrote(&list, &send_id, text);
                }
                app.said_sent(&list, &send_id, got, now);
            }
            Msg::ListTold(why) => app.page_told(why, now),
            Msg::ListPressed { ask, got } => app.pressed(&ask, got, now),
            Msg::ListNotSet { area, why } => app.not_set(area, why, now),
            Msg::SetupTold { list, ask, got } => app.setup_told(&list, &ask, got, now),
            Msg::Start(came) => app.start_came(came, now),
            Msg::Web(what) => match *what {
                ask_page::Tell::Trouble(text) => app.set_status(text, true, now),
                ask_page::Tell::Goes(a) => app.web_goes(a),
                ask_page::Tell::Waits { id, back } => app.web_waits(&id, back),
                ask_page::Tell::Again { id } => app.web_again(&id),
                ask_page::Tell::Back(a) => app.web_back(&a),
                ask_page::Tell::Arrived { who, answer, rev } => {
                    app.web_arrived(&who, answer, rev, now);
                }
            },
            Msg::Started {
                client_ref,
                text,
                error,
                new,
            } => {
                app.set_status(text, error, now);
                if error {
                    app.start_failed(&client_ref, now);
                } else {
                    app.started(&client_ref, new.map(|n| *n), now);
                }
            }
        }
    }
    listed
}

/// Keep a [`relay::Spare`] waiting for each other online machine, so opening a session there
/// skips the connection's set-up: the helper's link through the fleet server for machines
/// that report `attach`, else the shared ssh connection (kept open) and a shell on it.
fn warm_machines(app: &App) {
    let exe = helper_exe().ok();
    let mux = relay::ssh_mux_opts();
    let plan = warm_plan(
        &app.snap.server_capabilities,
        &app.snap.machines,
        app.local_machine(),
        exe.as_deref(),
        &mux,
    );
    for ssh in &plan.ssh {
        relay::warm_ssh(ssh);
    }
    relay::keep_spares(&plan.wants, &plan.ssh);
}

/// What [`warm_machines`] keeps up.
struct WarmPlan {
    /// The spares to keep.
    wants: Vec<relay::SpareWant>,
    /// The ssh targets whose shared connections are kept open (and closed after a sleep).
    ssh: Vec<String>,
}

/// [`warm_machines`]' plan for `machines`, this one (`here`) aside: an attach spare for each
/// online machine reporting `attach` behind a `server` that relays it (with `exe`, the
/// helper, known); else its ssh target
/// warmed, with an ssh spare when there are shared connections (`mux` not empty) and its
/// Claude Code command is plain.
fn warm_plan(
    server: &[String],
    machines: &[MachineInfo],
    here: Option<&str>,
    exe: Option<&Path>,
    mux: &[String],
) -> WarmPlan {
    let mut plan = WarmPlan {
        wants: Vec::new(),
        ssh: Vec::new(),
    };
    for m in machines {
        if !m.online || here == Some(m.name.as_str()) {
            continue;
        }
        if let Some(exe) = exe.filter(|_| has_attach(server, m)) {
            plan.wants.push(relay::attach_spare_want(exe, &m.name));
            continue;
        }
        let Some(ssh) = m.ssh.as_deref().filter(|t| relay::ssh_target_ok(t)) else {
            continue;
        };
        plan.ssh.push(ssh.to_owned());
        // Without a private socket folder for shared connections, no ssh spares: each would
        // be a full ssh handshake.
        if !mux.is_empty() {
            let claude = m.claude_cmd.as_deref().unwrap_or("claude");
            plan.wants.extend(relay::ssh_spare_want(mux, ssh, claude));
        }
    }
    plan
}

/// The helper's path (this binary), or why there is none.
fn helper_exe() -> Result<std::path::PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    live_exe(exe, |p| p.exists()).ok_or_else(|| "it was removed".to_owned())
}

/// `exe` (this binary's path) as something that still runs it: Linux names a binary an
/// upgrade replaced `<path> (deleted)`, so the new one at `<path>` is used when it `exists`.
/// None when there is none.
fn live_exe(exe: std::path::PathBuf, exists: impl Fn(&Path) -> bool) -> Option<std::path::PathBuf> {
    let Some(kept) = exe.to_str().and_then(|p| p.strip_suffix(" (deleted)")) else {
        return Some(exe);
    };
    let kept = Path::new(kept);
    exists(kept).then(|| kept.to_path_buf())
}

/// Whether `m` opens sessions through the fleet server ([`relay::attach_argv`]): it reports
/// `attach` and the server (its `server` capabilities) relays attach streams. An older server
/// has no relay, so its machines are opened over ssh.
fn has_attach(server: &[String], m: &MachineInfo) -> bool {
    use crate::fleet::proto::{capability, server_capability};
    server.iter().any(|c| c == server_capability::ATTACH)
        && m.capabilities.iter().any(|c| c == capability::ATTACH)
}

/// The ways an image pasted into a session on `m` gets there: through the fleet server with this
/// binary (`exe`) when both take shells, as the session itself is opened, then `m`'s own ssh
/// target, which may only be known on its network.
fn image_routes(server: &[String], m: &MachineInfo, exe: &Path) -> Vec<relay::ImageRoute> {
    use crate::fleet::proto::{capability, server_capability};
    let fleet = !exe.as_os_str().is_empty()
        && server.iter().any(|c| c == server_capability::SSH)
        && m.capabilities.iter().any(|c| c == capability::SSH);
    let fleet = fleet.then(|| relay::ImageRoute::Fleet {
        exe: exe.to_path_buf(),
        machine: m.name.clone(),
    });
    let direct = m.ssh.clone().map(|target| relay::ImageRoute::Direct {
        mux: relay::ssh_mux_opts(),
        target,
    });
    fleet.into_iter().chain(direct).collect()
}

/// Whether `s`, on `m` which is this machine, opens with `claude attach` here. One whose folder is
/// gone goes through this machine's agent, as it would on another: the agent gives it a folder that
/// Claude Code starts it in, or says why it can't.
fn opens_here(server: &[String], m: &MachineInfo, s: &FleetSession) -> bool {
    !has_attach(server, m) || !crate::fleet::claude::jobfiles::is_gone(Path::new(&s.info.cwd))
}

/// What opens `s` on `m`: `claude attach` here (`local`), else the helper `exe` through the
/// fleet server when `m` reports `attach` and the `server` relays it, else ssh (older agents
/// and servers). Err says why it can't.
fn remote_launch(
    server: &[String],
    m: &MachineInfo,
    s: &FleetSession,
    local: bool,
    exe: &Path,
) -> Result<Vec<String>, &'static str> {
    const NOT_PLAIN: &str = "its Claude Code command is not plain words";
    let claude = attach_claude(s, m);
    // An id that is not a plain job id could pass as an option to `claude attach`.
    if !crate::fleet::claude::jobfiles::valid_job_id(&s.info.job_id) {
        return Err("its job id is not plain");
    }
    if local {
        return relay::local_argv(claude, &s.info.job_id).ok_or(NOT_PLAIN);
    }
    if has_attach(server, m) {
        if !crate::fleet::attach::frame::plain_session_id(&s.info.session_id) {
            return Err("its session id is not plain");
        }
        return Ok(relay::attach_argv(exe, &m.name, Some(&s.info.session_id)));
    }
    match &m.ssh {
        Some(ssh) if !relay::ssh_target_ok(ssh) => Err("its ssh target is not a plain host"),
        Some(ssh) => relay::ssh_argv(
            &relay::ssh_mux_opts(),
            ssh,
            &s.info.cwd,
            claude,
            &s.info.job_id,
        )
        .ok_or(NOT_PLAIN),
        None => Err("it reports no ssh target (pooltime agent set --ssh)"),
    }
}

/// The Claude Code command that attaches to `s` on `m`: the session's own (pinned to its
/// profile), else the machine's (older agents), else `claude`.
fn attach_claude<'a>(s: &'a FleetSession, m: &'a MachineInfo) -> &'a str {
    s.info
        .attach_cmd
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .or(m.claude_cmd.as_deref())
        .unwrap_or("claude")
}

/// How often the row over an assistant's chat goes by what came in.
const CHAT_LOOKS: Duration = Duration::from_secs(1);

/// Hand the terminal to `claude attach` and take it back when that ends. With `chat`, its row stands
/// over the session, kept by what comes in meanwhile.
fn attach_session(
    term: &mut Term,
    app: &mut App,
    s: &FleetSession,
    chat: Option<(page::Chat, &newest::Newest)>,
) -> anyhow::Result<()> {
    let now = Instant::now();
    // Taken here, so an open that fails below leaves nothing to go back to.
    let trail = std::mem::take(&mut app.trail);
    relay::debug_log(&format!("attach requested {} ({})", s.info.name, s.machine));
    let Some(m) = app.snap.machines.iter().find(|m| m.name == s.machine) else {
        app.set_status(format!("{} is not in the fleet", s.machine), true, now);
        return Ok(());
    };
    let claude = attach_claude(s, m);
    let server = app.snap.server_capabilities.clone();
    let local = app.local_machine() == Some(m.name.as_str());
    // The helper is this binary; when it can't be found, this open goes over ssh instead.
    let exe = helper_exe();
    let ssh_only;
    let m = match &exe {
        Err(e) if !local && has_attach(&server, m) => {
            relay::debug_log(&format!("no path to this binary ({e}); opening over ssh"));
            ssh_only = MachineInfo {
                capabilities: Vec::new(),
                ..m.clone()
            };
            &ssh_only
        }
        _ => m,
    };
    let direct = local && (exe.is_err() || opens_here(&server, m, s));
    let attach = !direct && has_attach(&server, m);
    let links = app
        .links
        .as_ref()
        .filter(|_| !local)
        .and_then(|l| l.target(&m.name, &s.info.session_id, &s.info.cwd));
    relay::debug_log(&format!(
        "open {} on {} local={local} direct={direct}",
        s.info.job_id, m.name
    ));
    let exe = exe.unwrap_or_default();
    let argv = remote_launch(&server, m, s, direct, &exe);
    let online = m.online;
    let image_routes = if local {
        Vec::new()
    } else {
        image_routes(&server, m, &exe)
    };
    let argv = match argv {
        Ok(argv) => argv,
        Err(why) => {
            let text = format!("can't open sessions on {}: {why}", s.machine);
            app.set_status(text, true, now);
            return Ok(());
        }
    };
    if !online {
        let why = app.offline_words(&s.machine);
        app.set_status(why, true, now);
        return Ok(());
    }
    let cwd = direct.then_some(&s.info.cwd);
    // A remote session starts on the machine's waiting connection when there is one.
    let spare = if attach {
        relay::take_spare(&relay::attach_spare_key(&m.name))
    } else {
        m.ssh
            .as_deref()
            .filter(|_| !local)
            .and_then(|ssh| relay::take_spare(&relay::spare_key(ssh, claude)))
    };
    relay::debug_log(&format!("spare ready: {}", spare.is_some()));
    app.select(&RowId::session(&s.info.session_id));
    // It may open by itself, while a reply to another is typed.
    app.reply_left(Instant::now());
    // Say what is happening; the terminal keeps this frame up until the session has drawn.
    app.opening = Some((s.info.name.clone(), s.machine.clone()));
    term.draw(|f| {
        ui::render(f, app, Instant::now(), now_ms());
    })?;
    app.opening = None;
    // The session sets its own keyboard modes. Mouse and focus reporting go off first: reports
    // sent while the terminal is not raw would be echoed onto the screen. Focus mode is the
    // session's own while attached, so the view's focus is unknown until it is back.
    enhance_keys(false);
    execute!(io::stdout(), DisableMouseCapture, DisableFocusChange)?;
    presence::set_focus(None);
    leave_raw_mode()?;
    // The list, then the opening screen, stays up until the session has drawn; the relay
    // shows it in one synchronized frame.
    let started = Instant::now();
    let launch = match spare {
        Some(spare) => relay::Launch::Spare {
            spare,
            cwd: &s.info.cwd,
            job_id: &s.info.job_id,
            session_id: &s.info.session_id,
            fallback: &argv,
        },
        None => relay::Launch::Fresh {
            argv: &argv,
            cwd: cwd.map(Path::new),
        },
    };
    let session = format!("{}/{}", s.machine, s.info.job_id);
    // An earlier attach of this session that never left is not left beside the new one.
    relay::reap_stuck(&session);
    let own = app.link_ids(s);
    let (board, profile) = (app.news.clone(), app.profile.clone());
    let line = news::Line {
        board: &board,
        profile: &profile,
        own: &s.info.session_id,
    };
    let mut opening = |w: &relay::Waiting| -> io::Result<()> {
        term.draw(|f| ui::render_opening(f, app, s, w))?;
        Ok(())
    };
    // Claude Code on another machine reads that machine's clipboard: an image copied here goes
    // there with Ctrl+V.
    let machine = s.machine.clone();
    let paste = move || {
        let png = clipboard::read_image(&clipboard::dir())?;
        let (tx, done) = std::sync::mpsc::channel();
        let routes = image_routes.clone();
        std::thread::spawn(move || {
            let sent = relay::send_image(&routes, &png);
            let _ = std::fs::remove_file(&png);
            let _ = tx.send(sent);
        });
        Some(relay::Sending {
            machine: machine.clone(),
            done,
        })
    };
    let top = chat.map(|(c, newest)| (std::sync::Mutex::new((c, Instant::now())), newest));
    let row = top.as_ref().map(|(chat, newest)| {
        move |cols: u16| {
            let mut held = chat.lock().unwrap_or_else(|e| e.into_inner());
            let (chat, looked) = &mut *held;
            if looked.elapsed() >= CHAT_LOOKS {
                *looked = Instant::now();
                chat.look(newest);
            }
            chat.row(cols)
        }
    });
    // A question on this session's board opens as the page it is answered on.
    let board = s.info.board.as_ref().map(|b| b.path.clone());
    let pages = app.pages.clone().zip(board);
    let (its_machine, its_id) = (s.machine.clone(), s.info.session_id.clone());
    let clicked = move |url: &str| {
        let its = pages.as_ref();
        its.is_some_and(|(p, board)| p.clicked(&its_machine, &its_id, board, url))
    };
    let res = relay::attach(
        launch,
        &session,
        links.as_ref(),
        &own,
        (!local).then_some(&paste as relay::PasteImage),
        Some(line),
        &clicked,
        row.as_ref().map(|r| r as top_row::Line),
        Some(&mut opening),
    );
    // Seen there, and nothing of the list was on screen.
    app.news.mark(&mut app.snap.sessions);
    app.reading.focus(true);
    let back = Instant::now();
    // A session that ends at once could not be opened: say why instead of flashing back.
    let quick = started.elapsed() < Duration::from_secs(5);
    let quick_exit = match &res {
        Ok(relay::End::Exited(text) | relay::End::Ended(text)) if quick => Some(text),
        _ => None,
    };
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        SetTitle(TITLE),
        Clear(ClearType::All)
    )?;
    enable_raw_mode()?;
    enhance_keys(true);
    // The session turned bracketed paste and mouse reporting off on its way out.
    execute!(
        io::stdout(),
        EnableBracketedPaste,
        EnableMouseCapture,
        EnableFocusChange
    )?;
    // A fresh terminal forces a full redraw; `Terminal::clear` would ask the terminal for the
    // cursor position, which times out when keys typed during the attach are still queued.
    *term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    if let Err(e) = &res {
        app.set_status(format!("attach failed: {e}"), true, Instant::now());
    } else if let Some(text) = quick_exit {
        let why = if text.is_empty() {
            "it exited at once"
        } else {
            text
        };
        app.set_status(
            format!("could not open {}: {why}", s.info.name),
            true,
            Instant::now(),
        );
    } else if let Ok(relay::End::Ended(why)) = &res {
        // The helper gave up getting the link back, or the machine said why it ended.
        app.set_status(format!("{}: {why}", s.info.name), true, Instant::now());
    }
    // A move that closed it: back to the list, waiting to open it on its new machine.
    app.attach_ended(s, Instant::now());
    if let Ok(end) = &res {
        app.follow(s, end, trail);
    }
    // Draw the list inside the update the relay began, so the session gives way to it at once.
    term.draw(|f| {
        ui::render(f, app, Instant::now(), now_ms());
    })?;
    let mut out = io::stdout();
    out.write_all(relay::SYNC_END)?;
    out.flush()?;
    relay::debug_log(&format!("list back {:?} after the relay", back.elapsed()));
    // The list is up; now drop the session's late terminal replies (and keys typed meanwhile).
    relay::settle_input();
    while event::poll(Duration::ZERO)? {
        let _ = event::read()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
