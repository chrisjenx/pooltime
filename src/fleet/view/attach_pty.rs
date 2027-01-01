//! `pooltime view attach-pty`: a session on another machine in this terminal, through the fleet
//! server. It is to an agent's attach stream what ssh is to sshd: the view's relay runs it in a
//! PTY, it puts that terminal in raw mode and moves bytes both ways, sends the terminal's size,
//! and reconnects when the link goes. Started with a token in [`marks::ENV`], it tells the
//! relay when the link went, when a new attach is drawing and why it ends ([`marks`]).
//!
//! Nothing secret is on its command line (the token comes from `view.toml`), and it logs
//! nothing: no bytes, no session ids.

use std::future::Future;
use std::io::{Read, Write};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::client::{Client, ViewConfig};
use super::marks::{self, Mark};
use crate::fleet::attach::frame::{plain_session_id, plain_term, plain_word, Control};
use crate::fleet::retry;
use crate::fleet::route::{in_words, NOT_TRUSTED};
use crate::fleet::server::tunnel::NO_ANSWER;
use crate::fleet::tunnel::client::{Dialer, Ws};

/// The server pings every 5 s once the stream is paired: nothing at all for this long then
/// means the link is gone.
const SILENT: Duration = Duration::from_secs(15);
/// Before pairing nothing comes: the server waits up to 30 s for the agent's half
/// (`PAIR_WITHIN`) and closes the view's with its reason. A little over that.
const PAIRING: Duration = Duration::from_secs(35);
/// Reconnecting is given up this long after the link went: enough for the fleet server to
/// restart onto an update (and the machine's agent to report to it again, its own backoff
/// included) or the pool host to hand over.
pub const GIVE_UP: Duration = Duration::from_secs(120);
/// The first connection is given up after this long: a blip is waited out, and nobody looks at a
/// session that doesn't open for long.
const FIRST: Duration = Duration::from_secs(10);
/// `claude attach` there ended by one of these signals (128 + its number): hung up or killed
/// (by an agent restarting onto an update, which older agents report as an exit, or by
/// anything else), not left by the user or ended with its session. It is opened again, at
/// most [`HUNG_UP_MAX`] times.
const HUNG_UP: [i32; 3] = [128 + libc::SIGHUP, 128 + libc::SIGKILL, 128 + libc::SIGTERM];
const HUNG_UP_MAX: u32 = 3;
/// Bytes read from stdin at once.
const CHUNK: usize = 16 << 10;
/// A spare's line longer than this is not a session id.
const LINE_MAX: usize = 256;
const NOT_AN_ID: &str = "that is not a session id";

/// How long to wait before reconnect attempt `attempt` (from 0): 0.2, 0.5, 1, 2, then 4 s.
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(match attempt {
        0 => 200,
        1 => 500,
        2 => 1000,
        3 => 2000,
        _ => 4000,
    })
}

/// What a spare has read so far: `None` until a whole line (`\n`, or `\r` as Enter sends it on
/// a raw terminal); then the session id and the keys after it, or why it is refused.
fn spare_line(buf: &[u8]) -> Option<Result<(String, Vec<u8>), String>> {
    let Some(end) = buf.iter().position(|&b| b == b'\n' || b == b'\r') else {
        return (buf.len() > LINE_MAX).then(|| Err(NOT_AN_ID.to_owned()));
    };
    let mut rest = &buf[end + 1..];
    if buf[end] == b'\r' && rest.first() == Some(&b'\n') {
        rest = &rest[1..];
    }
    match std::str::from_utf8(&buf[..end]) {
        Ok(id) if plain_session_id(id) => Some(Ok((id.to_owned(), rest.to_vec()))),
        _ => Some(Err(NOT_AN_ID.to_owned())),
    }
}

/// Whether a stream closed before pairing with `reason` was refused (by the machine, or the
/// server for it), rather than not answered.
fn refusal(reason: &str) -> bool {
    reason != NO_ANSWER
}

/// Whether asking again brings nothing else: the server said it, or its certificate isn't trusted.
fn is_final(e: &anyhow::Error) -> bool {
    match retry::refused(e) {
        // Without words of its own it is a page of what stands before the server.
        Some(r) => {
            r.message != r.status.to_string()
                && !r.status.is_server_error()
                && r.status != reqwest::StatusCode::TOO_MANY_REQUESTS
        }
        None => in_words(e) == NOT_TRUSTED,
    }
}

/// `d` as the give-up message says it: `2 min`, `90s`.
fn span(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 && s.is_multiple_of(60) {
        format!("{} min", s / 60)
    } else {
        format!("{s}s")
    }
}

/// `COLORTERM` as passed on: `truecolor` when this terminal says it does 24-bit colour, else
/// nothing.
fn colorterm(env: Option<&str>) -> Option<String> {
    matches!(env, Some("truecolor" | "24bit")).then(|| "truecolor".to_owned())
}

/// This terminal's `var` (`TERM_PROGRAM`, `TERM_PROGRAM_VERSION`) as passed on: when plain.
fn env_word(var: &str) -> Option<String> {
    let v = std::env::var(var).ok()?;
    plain_word(&v).map(str::to_owned)
}

/// Open `session` (`None`: a spare, which connects first and then reads the session id as one
/// line from stdin) on `machine`. The session's exit code; 1 when it could not be opened, the
/// link could not be got back within `give_up` ([`GIVE_UP`]), or the terminal went (stdin
/// ended, SIGHUP, SIGTERM).
pub async fn run(
    cfg: ViewConfig,
    machine: &str,
    session: Option<&str>,
    give_up: Duration,
) -> anyhow::Result<i32> {
    // First: a spare's line must not be echoed.
    let _tty = RawTty::enter();
    let link = Link {
        client: Client::new(&cfg)?,
        dialer: Dialer::new(&cfg.server, cfg.trust, &cfg.cert, &cfg.token)?,
        machine,
    };
    let mut h = Helper {
        link,
        tty: Tty {
            rx: read_stdin(),
            closed: false,
            winch: signal(SignalKind::window_change())?,
            hup: signal(SignalKind::hangup())?,
            term: signal(SignalKind::terminate())?,
        },
        term: plain_term(&std::env::var("TERM").unwrap_or_default()).to_owned(),
        colorterm: colorterm(std::env::var("COLORTERM").ok().as_deref()),
        term_program: env_word("TERM_PROGRAM"),
        term_program_version: env_word("TERM_PROGRAM_VERSION"),
        session: session.map(str::to_owned),
        line: Vec::new(),
        wrote: false,
        give_up,
        marks: std::env::var(marks::ENV)
            .ok()
            .filter(|t| marks::token_ok(t)),
        lost_said: false,
        hung_up: 0,
    };
    Ok(h.run().await)
    // `_tty` restores the terminal here, on every way out.
}

/// How a connection ended.
enum End {
    /// The helper ends with this code (the session's, or 1 when the terminal went).
    Exit(i32),
    /// It cannot go on, for this reason: the agent's error, or the machine refused the stream
    /// (the server closed it, before pairing, with the machine's reason).
    Error(String),
    /// The link went before the session ended. `live`: the stream had got going (the agent
    /// had sent something); `reason`: the server's, when it closed it with one.
    Lost { live: bool, reason: Option<String> },
}

/// Since the link went: until when to try, the attempts so far and the last reason heard.
struct Outage {
    deadline: Instant,
    attempt: u32,
    reason: Option<String>,
}

/// The way to the agent: a grant, then the view's websocket.
struct Link<'a> {
    client: Client,
    dialer: Dialer,
    machine: &'a str,
}

impl Link<'_> {
    async fn connect(&self) -> anyhow::Result<Ws> {
        let grant = self.client.attach_grant(self.machine).await?;
        self.dialer
            .dial(&format!("/fleet/v1/attach/{}/view", grant.id))
            .await
    }
}

/// This terminal: its keys (read by a thread of its own, each read one message) and signals.
struct Tty {
    rx: mpsc::Receiver<Vec<u8>>,
    /// Stdin has ended.
    closed: bool,
    winch: Signal,
    hup: Signal,
    term: Signal,
}

/// SIGHUP or SIGTERM: the terminal (or whoever runs this) is done with it.
async fn quit(hup: &mut Signal, term: &mut Signal) {
    tokio::select! {
        _ = hup.recv() => {}
        _ = term.recv() => {}
    }
}

impl Tty {
    /// Await `f`, dropping whatever is typed (and resizes: the size is read again at `start`)
    /// meanwhile. `None` when the terminal goes first (stdin ends, SIGHUP, SIGTERM).
    async fn dropping<F: Future>(&mut self, f: F) -> Option<F::Output> {
        tokio::pin!(f);
        loop {
            tokio::select! {
                out = &mut f => return Some(out),
                keys = self.rx.recv(), if !self.closed => {
                    if keys.is_none() {
                        self.closed = true;
                        return None;
                    }
                }
                _ = self.winch.recv() => {}
                _ = quit(&mut self.hup, &mut self.term) => return None,
            }
        }
    }

    /// Await `f` while reconnecting: what is typed is dropped ([`Tty::dropping`]) once a
    /// session has `started`, else left queued for the next connection ([`Tty::keeping`]): a
    /// spare's line, its session id, must not be lost to a link that went before it came.
    async fn waiting<F: Future>(&mut self, started: bool, f: F) -> Option<F::Output> {
        if started {
            self.dropping(f).await
        } else {
            self.keeping(f).await
        }
    }

    /// Await `f`, keeping what is typed meanwhile for later. `None` on SIGHUP or SIGTERM.
    async fn keeping<F: Future>(&mut self, f: F) -> Option<F::Output> {
        tokio::select! {
            out = f => Some(out),
            _ = quit(&mut self.hup, &mut self.term) => None,
        }
    }
}

struct Helper<'a> {
    link: Link<'a>,
    tty: Tty,
    term: String,
    colorterm: Option<String>,
    /// Which terminal this is: Claude Code tells Shift+Enter from Enter only in one it knows.
    term_program: Option<String>,
    term_program_version: Option<String>,
    /// The session, once known (a spare's comes from its first line).
    session: Option<String>,
    /// A spare's line so far.
    line: Vec<u8>,
    /// Whether anything was written to the terminal.
    wrote: bool,
    give_up: Duration,
    /// The relay's token for [`marks`], when it reads them.
    marks: Option<String>,
    /// A [`Mark::Lost`] is out: the next stream's first output follows a [`Mark::Back`].
    lost_said: bool,
    /// How many times `claude attach` there was hung up ([`HUNG_UP`]) and opened again.
    hung_up: u32,
}

impl Helper<'_> {
    async fn run(&mut self) -> i32 {
        let mut ws = match self.first().await {
            None => return 1,
            Some(Ok(ws)) => ws,
            Some(Err(why)) => return self.fail(&why),
        };
        // Keys go through at once on the first connection: they are for this session.
        let mut live = true;
        let mut outage: Option<Outage> = None;
        loop {
            let deadline = outage.as_ref().map(|o| o.deadline);
            match self.pump(ws, live, deadline).await {
                End::Exit(code) => return code,
                End::Error(message) => return self.fail(&message),
                End::Lost { live, reason } => {
                    // The session's screen stays up, with the relay's notice over it.
                    if live && self.wrote && self.session.is_some() && !self.lost_said {
                        let machine = self.link.machine.to_owned();
                        self.mark(&Mark::Lost { machine });
                        self.lost_said = true;
                    }
                    // The budget runs from the loss of a stream that had got going; one that
                    // never did (refused, or never joined by the agent) spends the same one.
                    let o = match outage.take() {
                        Some(o) if !live => o,
                        _ => Outage {
                            deadline: Instant::now() + self.give_up,
                            attempt: 0,
                            reason: None,
                        },
                    };
                    outage = Some(Outage {
                        reason: reason.or(o.reason),
                        ..o
                    });
                }
            }
            let o = outage.as_mut().expect("set above");
            ws = match self.reconnect(o).await {
                Ok(ws) => ws,
                Err(None) => return 1,
                Err(Some(())) => {
                    let why = o.reason.as_deref().map(|r| format!(": {r}"));
                    let machine = self.link.machine;
                    return self.fail(&format!(
                        "lost the connection to {machine}{}; tried for {}, the session goes on there",
                        why.unwrap_or_default(),
                        span(self.give_up)
                    ));
                }
            };
            // Keys typed at a dead screen are dropped until the new attach shows something:
            // the new stream holds what it is sent until the agent joins, and none of it may
            // reach the session.
            live = false;
        }
    }

    /// The first connection, tried on [`backoff`] for [`FIRST`]; or why there is none. Keys typed
    /// meanwhile are kept. What the server itself says is final. `None` when the terminal went.
    async fn first(&mut self) -> Option<Result<Ws, String>> {
        let deadline = Instant::now() + self.give_up.min(FIRST);
        let mut attempt = 0;
        loop {
            let e = match self.tty.keeping(self.link.connect()).await? {
                Ok(ws) => return Some(Ok(ws)),
                Err(e) => e,
            };
            let wait = backoff(attempt);
            attempt += 1;
            if is_final(&e) || Instant::now() + wait >= deadline {
                return Some(Err(in_words(&e)));
            }
            self.tty.keeping(tokio::time::sleep(wait)).await?;
        }
    }

    /// Get the link back: a fresh grant and websocket, tried on [`backoff`] until `o`'s
    /// deadline. Keys typed meanwhile are dropped once a session has started; a spare not yet
    /// handed one keeps them, as they are its session id. `Err(Some(()))` when out of time,
    /// `Err(None)` when the terminal went.
    async fn reconnect(&mut self, o: &mut Outage) -> Result<Ws, Option<()>> {
        loop {
            let wait = backoff(o.attempt);
            if Instant::now() + wait >= o.deadline {
                return Err(Some(()));
            }
            o.attempt += 1;
            let started = self.session.is_some();
            let tty = &mut self.tty;
            tty.waiting(started, tokio::time::sleep(wait))
                .await
                .ok_or(None)?;
            let left = o.deadline.saturating_duration_since(Instant::now());
            let tried = tokio::time::timeout(left, self.link.connect());
            match self.tty.waiting(started, tried).await.ok_or(None)? {
                Ok(Ok(ws)) => return Ok(ws),
                Ok(Err(e)) => o.reason = Some(in_words(&e)),
                Err(_) => {}
            }
        }
    }

    /// Run one connection until it ends. `live`: whether keys go through before the agent has
    /// sent anything. `deadline`: when reconnecting is given up, which a stream that has not
    /// got going by then does not outlast (the server waits longer for the machine's half).
    async fn pump(&mut self, ws: Ws, mut live: bool, deadline: Option<Instant>) -> End {
        let (mut tx, mut rx) = ws.split();
        // Whether the stream got going: the agent sent output, or (a spare, nothing asked of
        // it yet) the server pinged it, which it does once the agent's half has joined.
        let mut going = false;
        // Anything heard: the server pings only once the stream is paired.
        let mut paired = false;
        let lost = |going: bool, reason: Option<String>| End::Lost {
            live: going,
            reason,
        };
        if let Some(session) = self.session.clone() {
            if !self.start(&mut tx, session).await {
                return lost(going, None);
            }
        }
        let mut heard = Instant::now();
        loop {
            let limit = if paired { SILENT } else { PAIRING };
            tokio::select! {
                msg = rx.next() => {
                    heard = Instant::now();
                    let was_paired = std::mem::replace(&mut paired, true);
                    match msg {
                        Some(Ok(Message::Binary(b))) => {
                            live = true;
                            going = true;
                            if std::mem::take(&mut self.lost_said) {
                                // A new attach: the relay shows it afresh.
                                self.mark(&Mark::Back);
                            }
                            if self.out(&b).is_err() {
                                // Nobody is reading this terminal any more.
                                close(tx, rx).await;
                                return End::Exit(1);
                            }
                        }
                        Some(Ok(Message::Text(t))) => match Control::parse(&t) {
                            Some(Control::Exit { code })
                                if HUNG_UP.contains(&code) && self.hung_up < HUNG_UP_MAX =>
                            {
                                self.hung_up += 1;
                                let why = format!("claude attach there was ended by signal {}", code - 128);
                                return lost(going, Some(why));
                            }
                            Some(Control::Exit { code }) => return End::Exit(code),
                            Some(Control::Error { message }) => return End::Error(message),
                            _ => {}
                        },
                        Some(Ok(Message::Close(frame))) => {
                            let reason = frame
                                .map(|f| f.reason.to_string())
                                .filter(|r| !r.is_empty());
                            // Closed with a reason before anything else came: the server could
                            // not pair it. Unless the machine just didn't answer, it refused,
                            // and asking again would only be refused again. Once the session
                            // has been on screen, though, a refusal may be for now only (an
                            // agent just restarted, its old streams not closed yet): it is
                            // asked again until the budget runs out.
                            if !was_paired && !self.wrote {
                                if let Some(why) = reason.as_deref().filter(|r| refusal(r)) {
                                    return End::Error(why.to_owned());
                                }
                            }
                            return lost(going, reason);
                        }
                        Some(Err(_)) | None => return lost(going, None),
                        // Pings are answered by the websocket itself.
                        Some(Ok(_)) => going |= self.session.is_none(),
                    }
                }
                keys = self.tty.rx.recv(), if !self.tty.closed => {
                    let Some(keys) = keys else {
                        // The terminal is gone (hung up).
                        self.tty.closed = true;
                        close(tx, rx).await;
                        return End::Exit(1);
                    };
                    if self.session.is_some() {
                        if live && !send(&mut tx, Message::Binary(keys.into())).await {
                            return lost(going, None);
                        }
                        continue;
                    }
                    self.line.extend_from_slice(&keys);
                    match spare_line(&self.line) {
                        None => {}
                        Some(Err(why)) => {
                            close(tx, rx).await;
                            return End::Error(why);
                        }
                        Some(Ok((session, rest))) => {
                            self.line.clear();
                            self.session = Some(session.clone());
                            if !self.start(&mut tx, session).await {
                                return lost(going, None);
                            }
                            if live
                                && !rest.is_empty()
                                && !send(&mut tx, Message::Binary(rest.into())).await
                            {
                                return lost(going, None);
                            }
                        }
                    }
                }
                _ = self.tty.winch.recv() => {
                    if self.session.is_some() {
                        let (cols, rows) = tty_size();
                        let size = Control::Size { cols, rows }.to_text();
                        if !send(&mut tx, Message::Text(size.into())).await {
                            return lost(going, None);
                        }
                    }
                }
                _ = quit(&mut self.tty.hup, &mut self.tty.term) => {
                    close(tx, rx).await;
                    return End::Exit(1);
                }
                _ = tokio::time::sleep_until(heard + limit) => return lost(going, None),
                _ = tokio::time::sleep_until(deadline.unwrap_or(heard + limit)), if !going && deadline.is_some() => {
                    return lost(going, None);
                }
            }
        }
    }

    /// Send `start` for `session`, at the terminal's size now.
    async fn start(&self, tx: &mut Tx, session: String) -> bool {
        let (cols, rows) = tty_size();
        let start = Control::Start {
            session,
            cols,
            rows,
            term: self.term.clone(),
            colorterm: self.colorterm.clone(),
            term_program: self.term_program.clone(),
            term_program_version: self.term_program_version.clone(),
        };
        send(tx, Message::Text(start.to_text().into())).await
    }

    /// Terminal output, as it comes.
    fn out(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.wrote = true;
        let mut out = std::io::stdout().lock();
        out.write_all(bytes)?;
        out.flush()
    }

    /// A mark for the relay, when it reads them.
    fn mark(&mut self, mark: &Mark) {
        if let Some(token) = &self.marks {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(&marks::encode(token, mark));
            let _ = out.flush();
        }
    }

    /// Print `message` as the last line (the terminal is raw: `\r\n`), and exit 1. The relay
    /// is told it too.
    fn fail(&mut self, message: &str) -> i32 {
        self.mark(&Mark::Fail {
            message: message.to_owned(),
        });
        let lead = if self.wrote { "\r\n" } else { "" };
        let _ = self.out(format!("{lead}{message}\r\n").as_bytes());
        1
    }
}

type Tx = SplitSink<Ws, Message>;

/// Send one frame; `false` when the link did not take it within [`SILENT`].
async fn send(tx: &mut Tx, msg: Message) -> bool {
    matches!(tokio::time::timeout(SILENT, tx.send(msg)).await, Ok(Ok(())))
}

/// Close the websocket, briefly.
async fn close(tx: Tx, rx: SplitStream<Ws>) {
    if let Ok(mut ws) = tx.reunite(rx) {
        let _ = tokio::time::timeout(Duration::from_secs(1), ws.close(None)).await;
    }
}

/// Stdin, read by a thread of its own: each read is one message.
fn read_stdin() -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
    // A plain thread, not the runtime's: it stays blocked in a read when the helper ends.
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = vec![0u8; CHUNK];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    rx
}

/// The terminal's size (columns, rows); 80x24 when it says none.
fn tty_size() -> (u16, u16) {
    // SAFETY: TIOCGWINSZ only writes the winsize it is given.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDIN_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 && ws.ws_row > 0 {
        (ws.ws_col, ws.ws_row)
    } else {
        (80, 24)
    }
}

/// Stdin in raw mode with no echo while this lives (when it is a terminal); restored on drop.
struct RawTty(Option<libc::termios>);

impl RawTty {
    fn enter() -> RawTty {
        // SAFETY: tcgetattr only writes the termios it is given; cfmakeraw edits a copy.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                return RawTty(None);
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &t) != 0 {
                return RawTty(None);
            }
            RawTty(Some(saved))
        }
    }
}

impl Drop for RawTty {
    fn drop(&mut self) {
        if let Some(saved) = &self.0 {
            // SAFETY: restoring the settings tcgetattr gave.
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, saved) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_schedule() {
        let ms: Vec<u128> = (0..7).map(|a| backoff(a).as_millis()).collect();
        assert_eq!(ms, [200, 500, 1000, 2000, 4000, 4000, 4000]);
    }

    #[test]
    fn spare_line_must_be_a_plain_id() {
        assert_eq!(spare_line(b"abc-1"), None);
        assert_eq!(
            spare_line(b"abc-123\n"),
            Some(Ok(("abc-123".into(), Vec::new())))
        );
        // Enter on a raw terminal, and keys already typed after it.
        assert_eq!(
            spare_line(b"abc-123\rhi"),
            Some(Ok(("abc-123".into(), b"hi".to_vec())))
        );
        for bad in [&b"a b\n"[..], b"\x1b[A\n", b"\n", b"../x\n"] {
            assert!(matches!(spare_line(bad), Some(Err(_))), "{bad:?}");
        }
        // No line in sight.
        assert!(matches!(spare_line(&[b'a'; LINE_MAX + 1]), Some(Err(_))));
    }

    #[test]
    fn only_an_unanswered_stream_is_not_a_refusal() {
        assert!(!refusal(NO_ANSWER));
        assert!(refusal("too many attach streams here"));
        assert!(refusal("the machine refused to open the session"));
    }

    /// A proxy answers with a page of its own while the server restarts: that is not the server's word.
    #[test]
    fn only_the_servers_own_words_end_the_opening_at_once() {
        let said = |status: u16, message: &str| {
            let status = reqwest::StatusCode::from_u16(status).unwrap();
            anyhow::Error::from(retry::Refused {
                status,
                retry_after: None,
                message: message.into(),
                code: None,
            })
        };
        assert!(is_final(&said(404, "no machine named attic")));
        for (status, message) in [
            (404, "404 Not Found"),
            (403, "403 Forbidden"),
            (502, "502 Bad Gateway"),
            (503, "mini is not there yet"),
            (429, "slow down"),
        ] {
            assert!(!is_final(&said(status, message)), "{status} {message}");
        }
    }

    #[test]
    fn colorterm_is_passed_on_only_for_truecolor() {
        assert_eq!(colorterm(Some("truecolor")).as_deref(), Some("truecolor"));
        assert_eq!(colorterm(Some("24bit")).as_deref(), Some("truecolor"));
        for other in [None, Some(""), Some("yes"), Some("truecolor;x")] {
            assert_eq!(colorterm(other), None, "{other:?}");
        }
    }
}
