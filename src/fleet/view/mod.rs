//! The fleet view: a terminal copy of Claude Code's agent view over every machine's sessions.

pub mod allow;
pub mod app;
pub mod assistant;
pub mod attach_pty;
mod clicks;
pub mod client;
pub mod clipboard;
pub mod coalesce;
mod crash;
mod ending;
pub mod escapes;
mod flags;
pub mod input;
pub mod links;
mod machines;
pub mod marks;
mod mirror;
pub mod model;
mod newest;
pub mod news;
pub mod pool;
pub mod presence;
pub mod relay;
pub mod relink;
#[cfg(test)]
mod relink_terms;
#[cfg(test)]
mod testterm;
pub mod ui;
pub mod upgrade;
mod wrapped;

use std::io::{self, Stdout, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::Context;
use crossterm::event::{
    self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, KeyEventKind, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::{cursor, execute};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use self::app::{Action, App};
use self::client::{Client, ViewConfig};
use self::model::RowId;
use self::upgrade::{Newer, Tasks};
use crate::config::{Care, Level, Paths};
use crate::fleet::agent::AgentConfig;
use crate::fleet::proto::{CommandResult, FleetSession, MachineInfo};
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
    /// The assistant's data, or why it could not be fetched.
    Assistant(Result<assistant::Fetched, String>),
    /// The server has the owner's answer to this item.
    AssistantSent {
        id: i64,
        /// What it put in front of that.
        in_front: Option<String>,
    },
    /// It said "later" once more of a job that was put off: that stays, and nothing was sent.
    AssistantKept { id: i64 },
    /// The same, with its several answers in one message.
    AssistantSentAsOne { id: i64, in_front: Option<String> },
    /// What came of asking an item's session for what its question lacks.
    AssistantAsked { id: i64, end: assistant::AskEnd },
    /// An answer did not go through, or (`unconfirmed`) nobody can say whether it did: the
    /// words go back to their decision, with why.
    AssistantRestore {
        id: i64,
        text: String,
        reason: String,
        unconfirmed: bool,
    },
    /// The machine has the owner's words for this item's session and could not wake it: they go when
    /// it next starts.
    AssistantQueued { id: i64 },
    /// The server has an answer to the item and keeps no text to tell whose.
    AssistantCantSay { id: i64 },
    /// Whether the server has an answer nobody confirmed (`None`: it can't say yet).
    AssistantSettled { id: i64, arrived: Option<bool> },
    /// What an open item card asked for.
    AssistantCard(Box<assistant::CardFetched>),
    /// What came of opening what an item has to look at.
    AssistantLooked {
        id: i64,
        failed: std::collections::HashMap<String, String>,
        opened: bool,
    },
    /// The tail of an open card's conversation (`None`: it couldn't be read).
    AssistantTranscript {
        id: i64,
        said: Option<Vec<assistant::Said>>,
    },
    /// The open card's session as its machine reads it (`None`: it couldn't be read).
    AssistantPeek {
        id: i64,
        peek: Option<Box<pooltime_plugin::Peek>>,
    },
    /// A level or care change was stored: the view fetches again to show it.
    AssistantSettingStored {
        scope: assistant::Scope,
        level: Option<Level>,
        care: Option<Care>,
        /// The server's answer: the setting as stored and the level in effect.
        answer: serde_json::Value,
    },
    /// A level or care change did not go through: nothing was stored, so what was sent is
    /// shown no longer.
    AssistantSettingFailed {
        scope: assistant::Scope,
        level: Option<Level>,
        care: Option<Care>,
    },
    /// The server wants the owner's say before sending this answer anyway.
    AssistantConflict {
        id: i64,
        text: String,
        reason: String,
    },
    /// The server's word on whether the owner now drives a session.
    AssistantDriving { session_id: String, on: bool },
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
    /// The answer to the start `client_ref`: the new session, none when it did not start.
    Started {
        client_ref: String,
        text: String,
        error: bool,
        new: Option<Box<app::Started>>,
    },
}

/// Puts the terminal back however the loop ends.
struct Screen;

/// Whether the terminal takes the kitty keyboard protocol, so Shift+Enter can be told from Enter.
static KEYS_ENHANCED: AtomicBool = AtomicBool::new(false);

/// Whether the terminal also says that a key is held, or let go of.
static KEYS_HELD: AtomicBool = AtomicBool::new(false);

/// Have the terminal say, when it can, whether a key is held or pressed anew, only while that counts
/// ([`App::assistant_asks_held`]): nothing else that reads its keys expects it.
fn tell_held(on: bool) {
    if !KEYS_ENHANCED.load(Ordering::Relaxed) || KEYS_HELD.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES;
    let mut out = io::stdout();
    let _ = if on {
        execute!(out, PushKeyboardEnhancementFlags(flags))
    } else {
        execute!(out, PopKeyboardEnhancementFlags)
    };
}

/// Ask the terminal to tell Shift+Enter from Enter (when it can), as Claude Code does.
fn enhance_keys(on: bool) {
    if !KEYS_ENHANCED.load(Ordering::Relaxed) {
        return;
    }
    tell_held(false);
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
            execute!(out, EnterAlternateScreen)?;
        }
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
        let _ = execute!(io::stdout(), LeaveAlternateScreen, cursor::Show);
    }
}

/// Run the interactive view until the user quits. `paths` is this machine's pooltime home,
/// whose daemon the header's pool line falls back to; `before` is what the view this one took the
/// place of left ([`upgrade::take`]).
pub async fn run(
    cfg: ViewConfig,
    fleet_dir: &Path,
    paths: &Paths,
    profile: Profile,
    mut before: Option<upgrade::Handover>,
) -> anyhow::Result<()> {
    if let Some(b) = before.as_mut().and_then(|h| h.presence.take()) {
        presence::go_on(b);
    }
    let client = Client::new(&cfg)?;
    let heartbeat = presence::spawn_heartbeat(client.clone());
    let (tx, rx) = channel::<Msg>();
    let pool_task = pool::enabled(fleet_dir).then(|| {
        let fleet = crate::fleet::tls::client_for(cfg.trust, &cfg.cert)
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
    let follower = {
        let (client, tx) = (client.clone(), tx.clone());
        tokio::spawn(async move {
            client
                .follow(|snap| {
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
    // Copies of media earlier versions downloaded to open in the Mac's apps.
    std::thread::spawn(|| {
        let _ = std::fs::remove_dir_all(crate::config::Paths::resolve().home.join("opened"));
    });
    let state = ViewState::load(fleet_dir);
    app.place = state.place;
    app.assistant.since = state
        .assistant_seen
        .unwrap_or_else(|| now_ms().saturating_sub(ASSISTANT_SINCE));
    app.here = std::env::current_dir()
        .ok()
        .and_then(|d| crate::fleet::claude::prs::project_at(&d));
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
    let End { place, seen, .. } = end;
    ViewState {
        place,
        assistant_seen: seen.or(state.assistant_seen),
    }
    .save(fleet_dir);
    Ok(())
}

/// What the view remembers between runs (`view-state.json`): where new sessions go, and when
/// the assistant was last looked at.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct ViewState {
    /// ctrl+o's choice ([`App::place`]).
    #[serde(default)]
    place: Option<String>,
    /// When the view last ran with the assistant on: what its "handled since" counts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assistant_seen: Option<u64>,
}

/// How far back "handled since" looks the first time (ms).
const ASSISTANT_SINCE: u64 = 24 * 3600 * 1000;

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

/// The view until it is quit, or its terminal fails: either way what the owner answered or
/// dismissed and is still held goes now, and what the server did not confirm is in the [`End`].
fn ui_loop(
    mut app: App,
    client: Client,
    rt: Tasks,
    tx: Sender<Msg>,
    rx: Inbox,
    restart: &Restart,
) -> (End, anyhow::Result<()>) {
    let mut places = coalesce::Coalescer::default();
    // The owner's answers and dismissed flags on their way: the end waits for them.
    let mut answers: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let res = ui_turns(
        &mut app,
        &client,
        &rt,
        &tx,
        &rx,
        &mut places,
        &mut answers,
        restart,
    );
    let now = Instant::now();
    // Reorders still waiting for the keys to stop go now, as do answers and dismissals still
    // held, and all get a moment to land.
    let mut sends: Vec<_> = places
        .flush()
        .into_iter()
        .map(|s| send_place(&rt, &client, &tx, s))
        .collect();
    sends.append(&mut answers);
    app.flags_quit();
    for a in app.held_due(now, true) {
        sends.extend(send_answer(&rt, &client, &tx, with_images(&app, a)));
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
    // What came of them, for the lines printed once the screen is restored.
    drain(&mut app, &mut places, &rx, now);
    let end = End {
        place: app.place.clone(),
        unsent: [app.assistant_unsent(), app.flags_unsent()].concat(),
        seen: app.assistant.seen.then(now_ms),
    };
    (end, res)
}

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
        state.save(&self.fleet_dir);
        relay::drop_spares();
        // The terminal stays raw, and goes on to mark pastes and Shift+Enter: what is typed until the
        // new version reads it is kept for that as it was meant.
        tell_held(false);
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
    restart: &Restart,
) -> anyhow::Result<()> {
    let (_screen, mut term) = Screen::enter()?;
    let start = Instant::now();
    // The dismisses in flight, each finished when its sender drops: a `u` right after waits for it, so
    // the restore never reaches the server first (and gets a 409).
    let mut dismissing: Vec<(i64, tokio::sync::oneshot::Receiver<()>)> = Vec::new();
    // Whether a session was open since the last turn, which took the spare for its machine.
    let mut spent = false;
    // Until when the frame of the version before stays up for the list to come.
    let mut kept = restart.took_over.then(|| start + upgrade::FRAME_KEPT);
    let mut last_input = start;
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
            let size = term.draw(|f| hit = ui::render(f, app, now, now_ms()))?.area;
            paint_links(&hit.links)?;
            app.reading.drawn(&hit.news, Instant::now());
            if first {
                io::stdout().write_all(relay::SYNC_END)?;
                io::stdout().flush()?;
            }
            size
        };
        app.page = hit.list_rows().saturating_sub(1).max(1);
        app.set_machines_overflow(hit.machines_overflow);
        app.width = size.width;
        app.assistant_fits();
        tell_held(app.assistant_asks_held(now));
        let mut action = Action::None;
        let mut wait = if app.has_linked() {
            Duration::ZERO
        } else {
            FRAME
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
        let now = Instant::now();
        // Before `drain`, which then takes in all that they had to say.
        let idle = rt.idle();
        if drain(app, places, rx, now) | std::mem::take(&mut spent) {
            warm_machines(app);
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
                let got = c.prompts(&session_id).await.map_err(|e| refusal(&e));
                let _ = tx.send(Msg::PromptRead { id, got });
            });
        }

        if let Some(req) = app.assistant_wanted(now) {
            let (c, tx) = (client.clone(), tx.clone());
            rt.spawn(async move {
                let got = fetch_assistant(&c, req)
                    .await
                    .map_err(|e| format!("could not read the assistant: {e:#}"));
                let _ = tx.send(Msg::Assistant(got));
            });
        }

        if let Some(req) = app.assistant_card_wanted() {
            // The transcript comes from the session's machine, maybe slowly: on its own.
            let (c, tx2) = (client.clone(), tx.clone());
            let (id, session_id, machine) = (req.id, req.session_id.clone(), req.machine.clone());
            rt.spawn(async move {
                let said = c
                    .transcript_tail(
                        &session_id,
                        machine.as_deref(),
                        assistant::CARD_TRANSCRIPT_FETCH,
                    )
                    .await
                    .ok()
                    .map(|p| assistant::said_lines(&p));
                let _ = tx2.send(Msg::AssistantTranscript { id, said });
            });
            // The session's open question and latest message, from its machine: on its own
            // too, so the card opens at once and fills in when it lands (not for a reply
            // already sent, whose card doesn't use it).
            if req.peek {
                let (c, tx3) = (client.clone(), tx.clone());
                let (id, session_id) = (req.id, req.session_id.clone());
                rt.spawn(async move {
                    let peek = c
                        .peek(&session_id, Some(0))
                        .await
                        .ok()
                        .map(|(_, p)| Box::new(p));
                    let _ = tx3.send(Msg::AssistantPeek { id, peek });
                });
            }
            let (c, tx) = (client.clone(), tx.clone());
            rt.spawn(async move {
                let _ = tx.send(Msg::AssistantCard(Box::new(fetch_card(&c, req).await)));
            });
        }

        // After `drain`: a session started while another was open is listed by now.
        if app.has_linked() {
            action = app.open_linked(now);
        }
        let mut attach = app.take_pending_attach(now);
        let action = match refuse_offline(action, app) {
            Ok(a) => a,
            Err(why) => {
                app.set_status(why, true, now);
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
            a @ Action::DismissFlag(_) => {
                answers.extend(send_answer(rt, client, tx, (a, Vec::new())))
            }
            Action::Respawn(s) => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let name = s.info.name;
                    let r = c.session_action(&s.info.session_id, "respawn").await;
                    let (text, error) = match r {
                        Ok((_, r)) => (format!("{name}: {}", model::respawn_words(&r)), false),
                        Err(e) => (format!("can't respawn {name}: {}", refusal(&e)), true),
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
                            text: format!("can't move {name}: {}", refusal(&e)),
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
                            text: format!("can't abort the move of {name}: {}", refusal(&e)),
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
            Action::Reply(s, text, images) => {
                let c = client.clone();
                let id = s.info.session_id.clone();
                let sent = format!("sent to {}", s.info.name);
                spawn_change(rt, tx, s, "reply", Some(sent), async move {
                    c.reply(&id, &text, &clipboard::load(&images)?).await
                });
            }
            Action::AssistantSaw { id, job } => {
                let c = client.clone();
                // Nothing to say when it fails: only another view doesn't know it then.
                rt.spawn(async move { c.assistant_looked(id, job).await.ok() });
            }
            a @ (Action::AssistantAnswer { .. }
            | Action::AssistantAnswers { .. }
            | Action::AssistantAsk(_)
            | Action::AssistantSay { .. }
            | Action::AssistantSettle { .. }) => {
                answers.extend(send_answer(rt, client, tx, with_images(app, a)));
            }
            Action::AssistantSetting { scope, level, care } => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let set = c
                        .assistant_set(
                            &scope,
                            level.map_or(client::Field::Keep, client::Field::Set),
                            care.map_or(client::Field::Keep, client::Field::Set),
                        )
                        .await;
                    let msg = match set {
                        // The view says what it did and what it covers.
                        Ok(answer) => Msg::AssistantSettingStored {
                            scope,
                            level,
                            care,
                            answer,
                        },
                        Err(e) => {
                            // Nothing was stored: what was sent must not show, or be stepped
                            // from.
                            let _ = tx.send(Msg::AssistantSettingFailed { scope, level, care });
                            Msg::Done {
                                text: format!("could not change the setting: {e:#}"),
                                error: true,
                                open: None,
                            }
                        }
                    };
                    let _ = tx.send(msg);
                });
            }
            Action::AssistantPause(paused) => {
                let c = client.clone();
                spawn_assistant(rt, tx, "pause or resume", move || async move {
                    c.assistant_pause(paused).await?;
                    Ok(if paused {
                        "paused: nothing is sent".to_owned()
                    } else {
                        "resumed".to_owned()
                    })
                });
            }
            Action::AssistantDriving { session_id, on } => {
                let (c, tx) = (client.clone(), tx.clone());
                rt.spawn(async move {
                    let msg = match c.assistant_driving(&session_id, on).await {
                        Ok(v) => Msg::AssistantDriving {
                            on: v["driving"].as_bool().unwrap_or(on),
                            session_id,
                        },
                        Err(e) => Msg::Done {
                            text: format!("could not take over or hand back: {e:#}"),
                            error: true,
                            open: None,
                        },
                    };
                    let _ = tx.send(msg);
                });
            }
            Action::AssistantDismiss(id) => {
                let c = client.clone();
                let (done, wait) = tokio::sync::oneshot::channel::<()>();
                dismissing.retain_mut(|(_, w)| {
                    matches!(
                        w.try_recv(),
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    )
                });
                dismissing.push((id, wait));
                spawn_assistant(rt, tx, "dismiss", move || async move {
                    let sent = c.assistant_dismiss(id).await;
                    drop(done);
                    sent?;
                    Ok("off the list · u to bring it back".to_owned())
                });
            }
            Action::AssistantBringBack(id) => {
                let c = client.clone();
                let at = dismissing.iter().rposition(|(d, _)| *d == id);
                let wait = at.map(|n| dismissing.remove(n).1);
                spawn_assistant(rt, tx, "bring it back", move || async move {
                    if let Some(w) = wait {
                        let _ = w.await;
                    }
                    c.assistant_restore(id).await?;
                    Ok("brought back".to_owned())
                });
            }
            Action::AssistantConfirm(id) => {
                let c = client.clone();
                spawn_assistant(rt, tx, "confirm", move || async move {
                    let v = c.assistant_confirm(id).await?;
                    Ok(if v["kind"] == "would_reply" {
                        "noted: it would have been right".to_owned()
                    } else {
                        "kept".to_owned()
                    })
                });
            }
            Action::AssistantDismissSuggestion { profile, project } => {
                let c = client.clone();
                spawn_assistant(rt, tx, "dismiss the suggestion", move || async move {
                    c.assistant_dismiss_suggestion(&profile, &project).await?;
                    Ok("suggestion dismissed".to_owned())
                });
            }
            Action::AssistantUndo(id) => {
                let c = client.clone();
                spawn_assistant(rt, tx, "undo", move || async move {
                    c.assistant_undo(id).await?;
                    Ok("undone".to_owned())
                });
            }
            Action::AssistantWrong { id, text } => {
                let c = client.clone();
                spawn_assistant(rt, tx, "mark it wrong", move || async move {
                    c.assistant_wrong(id, text.as_deref()).await?;
                    Ok("marked wrong".to_owned())
                });
            }
            Action::AssistantLook(o) => {
                let (c, tx, links) = (client.clone(), tx.clone(), app.links.clone());
                rt.spawn(async move {
                    let browser = |url: &str| crate::cli::client::open_browser(url);
                    let (failed, opened) = assistant::looks::open(&c, links, &o, browser).await;
                    let _ = tx.send(Msg::AssistantLooked {
                        id: o.id,
                        failed,
                        opened,
                    });
                });
            }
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
        // What was held long enough; opening a session leaves the page, so all of it then.
        for a in app.held_due(now, attach.is_some()) {
            answers.extend(send_answer(rt, client, tx, with_images(app, a)));
        }
        answers.retain(|h| !h.is_finished());
        if let Some(s) = attach {
            away(app, |app| attach_session(&mut term, app, &s))?;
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
        Event::Key(k) if k.kind == KeyEventKind::Release => {
            app.assistant_key_up(k.code);
            Action::None
        }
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

/// `action`, unless it would act on a session whose machine is offline: then why it can't.
fn refuse_offline(action: Action, app: &App) -> Result<Action, String> {
    let offline = |s: &&FleetSession| s.offline_since.is_some();
    let row = match &action {
        Action::Stop(s)
        | Action::Pin(s, _)
        | Action::Respawn(s)
        | Action::Rename(s, _)
        | Action::Automated(s, _)
        | Action::MovePin(s, _)
        | Action::Reply(s, _, _) => Some(s).filter(offline),
        Action::Move { session, .. } | Action::AbortMove { session, .. } => {
            Some(session).filter(offline)
        }
        // The server removes it once its machine is back.
        Action::Remove(_) if app.can_remove_away() => None,
        Action::Remove(all) => all.iter().find(offline),
        Action::Reorder(all) => all.iter().map(|(s, _)| s).find(offline),
        _ => None,
    };
    match row.and_then(|s| model::offline_refusal(s, &app.snap, app.local_machine())) {
        Some(why) => Err(why),
        None => Ok(action),
    }
}

/// How the view ended: where new sessions go, when the assistant was last looked at, and a line
/// for each answer and dismissal of the owner's that the server did not confirm.
struct End {
    place: Option<String>,
    seen: Option<u64>,
    unsent: Vec<String>,
}

/// `a` with the images its words name.
fn with_images(app: &App, a: Action) -> (Action, assistant::Images) {
    let images = app.images_with(&a);
    (a, images)
}

/// An image of answer `id` could not be read: its words come back, as nothing goes without it.
fn unread(id: i64, text: String, e: &anyhow::Error) -> Msg {
    Msg::AssistantRestore {
        id,
        text,
        reason: assistant::unread_image(e),
        unconfirmed: false,
    }
}

/// Send one of the owner's answers (or more words for an answered session), ask what became of
/// one, or dismiss a flag; what comes of it is a message. `None` for any other action.
fn send_answer(
    rt: &Tasks,
    client: &Client,
    tx: &Sender<Msg>,
    (a, images): (Action, assistant::Images),
) -> Option<tokio::task::JoinHandle<()>> {
    let (c, tx) = (client.clone(), tx.clone());
    Some(match a {
        Action::AssistantAnswer { id, text, force } => rt.spawn(async move {
            let images = match clipboard::load(&images) {
                Ok(images) => images,
                Err(e) => {
                    let _ = tx.send(unread(id, text, &e));
                    return;
                }
            };
            let msg = match c.assistant_answer(id, &text, &images, force).await {
                Ok(v) => answer_went(id, 1, &v),
                Err(e) => answer_failed(id, text, force, &e),
            };
            let _ = tx.send(msg);
        }),
        Action::AssistantAnswers {
            id,
            answers,
            text,
            force,
        } => rt.spawn(async move {
            let images = match clipboard::load(&images) {
                Ok(images) => images,
                Err(e) => {
                    let _ = tx.send(unread(id, text, &e));
                    return;
                }
            };
            let msg = match c.assistant_answers(id, &answers, &images, force).await {
                Ok(v) => answer_went(id, answers.len(), &v),
                Err(e) => answer_failed(id, text, force, &e),
            };
            let _ = tx.send(msg);
        }),
        Action::AssistantSay {
            id,
            session_id,
            text,
        } => rt.spawn(async move {
            let images = match clipboard::load(&images) {
                Ok(images) => images,
                Err(e) => {
                    let _ = tx.send(unread(id, text, &e));
                    return;
                }
            };
            let msg = match c.reply(&session_id, &text, &images).await {
                Ok((_, r)) if r.ok => Msg::AssistantSent { id, in_front: None },
                Ok((m, r)) => say_refused(id, text, &m, r.error),
                Err(e) => answer_failed(id, text, true, &e),
            };
            let _ = tx.send(msg);
        }),
        Action::AssistantAsk(id) => rt.spawn(async move {
            let end = match c.assistant_ask(id).await {
                Ok(_) => assistant::AskEnd::Asked,
                Err(e) => assistant::ask_failed(&e),
            };
            let _ = tx.send(Msg::AssistantAsked { id, end });
        }),
        Action::AssistantSettle { id, text } => rt.spawn(async move {
            let item = c.assistant_item(id).await.ok();
            let _ = tx.send(settled(id, item.as_ref(), &text));
        }),
        Action::DismissFlag(s) => {
            let id = s.info.session_id.clone();
            let since = s.info.needs_you.as_ref().map(|f| f.since);
            rt.spawn(async move {
                let error = match c.dismiss_flag(&id, since).await {
                    Ok((_, r)) if r.ok => None,
                    Ok((m, r)) => Some(r.error.unwrap_or_else(|| format!("{m} refused it"))),
                    Err(e) => Some(format!("{e:#}")),
                };
                let _ = tx.send(Msg::Dismissed {
                    session_id: id,
                    since,
                    error,
                });
            })
        }
        _ => return None,
    })
}

/// What the server's `v` says of answer `id`, given to `n` questions.
fn answer_went(id: i64, n: usize, v: &serde_json::Value) -> Msg {
    let in_front = v["in_front"].as_str().map(str::to_owned);
    match v["sent_as"].as_str() {
        // A bare "later" to a job that was put off already: nothing went.
        Some("kept") => Msg::AssistantKept { id },
        Some("message") if n > 1 => Msg::AssistantSentAsOne { id, in_front },
        _ => Msg::AssistantSent { id, in_front },
    }
}

/// The words `text` to a session that `machine` answered with `error`: it did not take them, or
/// has them and could not wake the session.
fn say_refused(id: i64, text: String, machine: &str, error: Option<String>) -> Msg {
    let error = error.unwrap_or_else(|| format!("{machine} refused it"));
    if is_queued(&error) {
        return Msg::AssistantQueued { id };
    }
    Msg::AssistantRestore {
        id,
        text,
        reason: error,
        unconfirmed: false,
    }
}

/// Whether a session's machine says that it has the words and could not wake it.
fn is_queued(error: &str) -> bool {
    error.contains(crate::fleet::claude::actions::REPLY_QUEUED)
}

/// What the server's `item` (`None`: it could not be asked) says of the answer `text` to it.
fn settled(id: i64, item: Option<&serde_json::Value>, text: &str) -> Msg {
    let arrived = item.and_then(|i| answer_arrived(i, text));
    // Answered, and by what is not kept: asking again tells no more.
    if arrived.is_none() && item.is_some_and(|i| i["resolution"].is_string()) {
        return Msg::AssistantCantSay { id };
    }
    Msg::AssistantSettled { id, arrived }
}

/// Whether `item` (as the server has it now) carries `text` as the owner's answer; `None` while
/// it is still open, or when it was answered in a profile that keeps no text: by whom and with
/// what, nobody can say.
fn answer_arrived(item: &serde_json::Value, text: &str) -> Option<bool> {
    let resolution = item["resolution"].as_str()?;
    if resolution != "answered" {
        return Some(false);
    }
    let said = item["owner_text"].as_str()?;
    Some(said.trim() == text.trim())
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
            text: format!("could not {what}: {e:#}"),
            error: true,
            open: None,
        },
    }
}

/// What the server said when it refused, else the error.
fn refusal(e: &anyhow::Error) -> String {
    crate::fleet::retry::refused(e).map_or_else(|| format!("{e:#}"), |r| r.message.clone())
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

/// Read what Assistant mode and the list header need: the overview, and the projects when
/// asked for.
async fn fetch_assistant(
    c: &Client,
    req: assistant::Request,
) -> anyhow::Result<assistant::Fetched> {
    let profile = req.profile.as_deref();
    let (overview, projects) =
        tokio::try_join!(c.assistant_overview(Some(req.since), profile), async {
            match req.projects {
                true => c.assistant_projects(profile).await.map(Some),
                false => Ok(None),
            }
        })?;
    Ok(assistant::Fetched {
        version: req.version,
        seq: req.seq,
        profile: req.profile,
        overview: serde_json::from_value(overview).context("decode the assistant's overview")?,
        projects: projects
            .map(serde_json::from_value)
            .transpose()
            .context("decode the assistant's projects")?,
    })
}

/// What the item card shows beyond the lists: the item as the server has it now and its
/// session's latest activity (the tail of its conversation is fetched on its own). Any failing
/// leaves the card with what the lists gave it.
async fn fetch_card(c: &Client, req: assistant::CardRequest) -> assistant::CardFetched {
    let (item, recent) = tokio::join!(
        c.assistant_item(req.id),
        c.assistant_activity(
            Some(assistant::CARD_RECENT_FETCH),
            Some(&req.session_id),
            req.profile.as_deref()
        )
    );
    assistant::CardFetched {
        id: req.id,
        item: item.ok().and_then(|v| serde_json::from_value(v).ok()),
        recent: recent
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
    }
}

/// What an answer that did not go through becomes: its words back on their decision with why.
/// A 409 that `force` gets past (the session moved on, or could not be checked) can be sent
/// anyway from there, asked once: an answer sent with `force` is never asked about again.
fn answer_failed(id: i64, text: String, force: bool, e: &anyhow::Error) -> Msg {
    let refused = crate::fleet::retry::refused(e);
    if let Some(reason) = refused
        .filter(|r| !force && r.status == reqwest::StatusCode::CONFLICT)
        .and_then(|r| assistant::force_reason(&r.message))
    {
        return Msg::AssistantConflict { id, text, reason };
    }
    if refused.is_some_and(|r| is_queued(&r.message)) {
        return Msg::AssistantQueued { id };
    }
    // Once the server had it, it may still be delivering it (a reply waits on the session's
    // machine): only a refusal, or never having reached the server, is a plain "not sent".
    let connected = !e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_connect)
    });
    let unconfirmed = match refused {
        Some(r) => r.status == reqwest::StatusCode::GATEWAY_TIMEOUT,
        None => connected,
    };
    let reason = match refused {
        Some(r) if r.message.contains("already resolved") => assistant::ALREADY.to_owned(),
        Some(r) if r.code.as_deref() == Some("answered_first") => {
            "answered in the session first".to_owned()
        }
        Some(r) if r.code.as_deref() == Some("hidden_label") => {
            "part of that label is hidden: answer in your own words".to_owned()
        }
        _ if unconfirmed => assistant::UNCONFIRMED.to_owned(),
        Some(r) => r.message.lines().next().unwrap_or_default().to_owned(),
        None => "can't reach the fleet server".to_owned(),
    };
    Msg::AssistantRestore {
        id,
        text,
        reason,
        unconfirmed,
    }
}

/// Run an assistant action; its answer is `ok` (shown) or an error that says what could not be
/// done and why, in the server's words.
fn spawn_assistant<F, Fut>(rt: &Tasks, tx: &Sender<Msg>, what: &'static str, call: F)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<String>> + Send + 'static,
{
    let tx = tx.clone();
    rt.spawn(async move {
        let msg = match call().await {
            Ok(text) => Msg::Done {
                text,
                error: false,
                open: None,
            },
            Err(e) => Msg::Done {
                text: format!("could not {what}: {e:#}"),
                error: true,
                open: None,
            },
        };
        let _ = tx.send(msg);
    });
}

/// Make each PR number and file reference on screen an OSC 8 hyperlink by writing it again over
/// itself (ratatui has no hyperlinks of its own); the cursor is left where the frame put it.
fn paint_links(links: &[ui::Link]) -> io::Result<()> {
    use crossterm::style::{Attribute, Print, ResetColor, SetAttribute, SetForegroundColor};
    if links.is_empty() {
        return Ok(());
    }
    let mut out = io::stdout();
    crossterm::queue!(out, cursor::SavePosition)?;
    // Only links [`ui::safe_url`] passed and ones the view made ([`links::refs`]: percent-encoded,
    // text without controls) are listed: an agent's URL can't carry escapes here.
    for l in links {
        crossterm::queue!(out, cursor::MoveTo(l.x, l.y))?;
        if let Some(ratatui::style::Color::Rgb(r, g, b)) = l.fg {
            crossterm::queue!(
                out,
                SetForegroundColor(crossterm::style::Color::Rgb { r, g, b })
            )?;
        }
        if l.bold {
            crossterm::queue!(out, SetAttribute(Attribute::Bold))?;
        }
        if l.underlined {
            crossterm::queue!(out, SetAttribute(Attribute::Underlined))?;
        }
        // The same `id` on each row of one broken over rows: the terminal takes them for one.
        let id = links.iter().position(|o| o.url == l.url).unwrap_or(0);
        crossterm::queue!(
            out,
            Print(format!(
                "\x1b]8;id=pt{id};{}\x1b\\{}\x1b]8;;\x1b\\",
                l.url, l.text
            )),
            SetAttribute(Attribute::Reset),
            ResetColor
        )?;
    }
    crossterm::queue!(out, cursor::RestorePosition)?;
    out.flush()
}

/// What waits for the view's loop, and the list that [`Msg::Listed`] announces.
type Inbox = (Receiver<Msg>, newest::Newest);

/// Take in all that waits. Whether the fleet's list is a new one.
fn drain(app: &mut App, places: &mut coalesce::Coalescer, rx: &Inbox, now: Instant) -> bool {
    let (rx, newest) = rx;
    let mut listed = false;
    while let Ok(m) = rx.try_recv() {
        match m {
            Msg::Listed(mut arrived) => {
                app.connected = true;
                app.sessions_passed(std::mem::take(&mut arrived.passed), now);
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
                    for id in std::iter::once(&session_id).chain(&dropped) {
                        app.change_failed(id);
                    }
                    app.set_status(text, true, now);
                }
            }
            Msg::Failed { session_id, text } => {
                app.change_failed(&session_id);
                app.set_status(text, true, now);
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
            Msg::Assistant(Ok(fetched)) => app.assistant_loaded(fetched),
            Msg::Assistant(Err(text)) => app.assistant_failed(text, now),
            Msg::AssistantCard(fetched) => app.assistant_card_loaded(*fetched),
            Msg::AssistantLooked { id, failed, opened } => app.assistant_looked(id, failed, opened),
            Msg::AssistantTranscript { id, said } => app.assistant_card_transcript(id, said),
            Msg::AssistantPeek { id, peek } => app.assistant_card_peek(id, peek.map(|p| *p)),
            Msg::AssistantSettingStored {
                scope,
                level,
                care,
                answer,
            } => {
                app.assistant_setting_said(&scope, level, care, &answer, now);
                app.assistant_setting_stored(&scope, level, care);
            }
            Msg::AssistantSettingFailed { scope, level, care } => {
                app.assistant_setting_failed(&scope, level, care);
            }
            Msg::AssistantSent { id, in_front } => {
                app.assistant_sent_with(id, in_front);
                app.assistant_sent(id, now);
            }
            Msg::AssistantKept { id } => app.assistant_kept(id, now),
            Msg::AssistantSentAsOne { id, in_front } => {
                app.assistant_sent_with(id, in_front);
                app.assistant_sent_as_one(id, now);
            }
            Msg::AssistantAsked { id, end } => app.assistant_asked(id, end, now),
            Msg::AssistantRestore {
                id,
                text,
                reason,
                unconfirmed,
            } => app.assistant_restore(id, text, reason, unconfirmed, now),
            Msg::AssistantQueued { id } => app.assistant_queued(id, now),
            Msg::AssistantCantSay { id } => app.assistant_cant_say(id),
            Msg::AssistantSettled { id, arrived } => app.assistant_settled(id, arrived, now),
            Msg::AssistantConflict { id, text, reason } => {
                app.assistant_conflict(id, text, reason, now);
            }
            Msg::AssistantDriving { session_id, on } => {
                app.assistant_driving(&session_id, on);
                let text = if on {
                    "you have the session: the assistant leaves it alone"
                } else {
                    "handed the session back to the assistant"
                };
                app.set_status(text, false, now);
            }
            Msg::PromptRead { id, got } => app.ask_read(&id, got, now),
            Msg::PromptAnswered {
                answer,
                name,
                outcome,
            } => app.ask_answered(&answer, &name, outcome, now),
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

/// Hand the terminal to `claude attach` and take it back when that ends.
fn attach_session(term: &mut Term, app: &mut App, s: &FleetSession) -> anyhow::Result<()> {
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
    let attach = !local && has_attach(&server, m);
    let links = app
        .links
        .as_ref()
        .filter(|_| !local)
        .and_then(|l| l.target(&m.name, &s.info.session_id, &s.info.cwd));
    relay::debug_log(&format!(
        "open {} on {} local={local}",
        s.info.job_id, m.name
    ));
    let exe = exe.unwrap_or_default();
    let argv = remote_launch(&server, m, s, local, &exe);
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
    let cwd = local.then_some(&s.info.cwd);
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
    let res = relay::attach(
        launch,
        &session,
        links.as_ref(),
        &own,
        (!local).then_some(&paste as relay::PasteImage),
        Some(line),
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
    execute!(io::stdout(), EnterAlternateScreen, Clear(ClearType::All))?;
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
