//! An upgrade under an open `pooltime view`: the installed binary becomes another version. A
//! script that says it is version 99.0.0 stands in for that and goes on as the real one, so what
//! runs then is still older than what is installed.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pooltime::fleet::proto::{
    capability, server_capability, MachineInfo, SessionState, SessionStatus, Snapshot,
};
use tokio::sync::broadcast;

use crate::view_crash::{fleet, session};
use crate::view_ends::View;

const LINE: &str = "pooltime v99.0.0 is installed";
/// Far longer than anything here takes on a busy machine.
const LONG: Duration = Duration::from_secs(60);

/// A view that runs an installed binary.
struct Installed {
    v: View,
    bin: PathBuf,
    lists: broadcast::Sender<Snapshot>,
}

/// A file of its own, not a `script()`: an upgrade renames it over what is installed.
fn executable(at: &Path, text: &str) {
    std::fs::write(at, text).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fleet server whose lists only a later version can read.
async fn of_a_later_kind() -> String {
    let events = || async {
        use futures_util::StreamExt;
        let first = "event: snapshot\ndata: {\"machines\": \"elsewhere\"}\n\n";
        let first = futures_util::stream::once(async move { Ok::<_, std::io::Error>(first) });
        axum::body::Body::from_stream(first.chain(futures_util::stream::pending()))
    };
    let app = axum::Router::new().route("/fleet/v1/events", axum::routing::get(events));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

impl Installed {
    /// With `text` on screen, of a server that sends a list, or (`unreadable`) one from which the
    /// view can't make anything.
    async fn at(unreadable: bool, text: &str) -> Installed {
        let home = tempfile::tempdir().unwrap();
        // Not in cargo's `target`, whose builds nothing upgrades.
        let bin = home.path().canonicalize().unwrap().join("bin/pooltime");
        std::fs::create_dir(bin.parent().unwrap()).unwrap();
        let built = env!("CARGO_BIN_EXE_pooltime");
        if std::fs::hard_link(built, &bin).is_err() {
            std::fs::copy(built, &bin).unwrap();
        }
        let claude = home.path().join("claude");
        crate::support::scripts::script(
            &claude,
            "#!/bin/sh\nstty raw -echo\nprintf '\\033[2J\\033[HTHE SESSION\\r\\n'\n\
             head -c 1 >/dev/null\n",
        );
        std::fs::create_dir(home.path().join("fleet")).unwrap();
        std::fs::write(
            home.path().join("fleet/agent.toml"),
            "server = \"http://127.0.0.1:1\"\ntoken = \"t\"\nmachine = \"desk\"\ncert = \"c\"\n",
        )
        .unwrap();
        let claude = claude.to_str().unwrap();
        let list = Snapshot {
            machines: vec![MachineInfo {
                name: "desk".into(),
                online: true,
                ..Default::default()
            }],
            sessions: vec![
                session("desk", "one", claude),
                session("desk", "two", claude),
                session("desk", "three", claude),
            ],
            ..Default::default()
        };
        let (lists, _) = broadcast::channel(8);
        let server = match unreadable {
            true => of_a_later_kind().await,
            false => fleet(list, lists.clone()).await,
        };
        let mut v = View::start_by(std::process::Command::new(&bin), home, &server);
        v.shows(text).await;
        Installed { v, bin, lists }
    }

    async fn start() -> Installed {
        Installed::at(false, "the three").await
    }

    fn file(&self, name: &str) -> PathBuf {
        self.v.home.path().join(name)
    }

    /// Install 99.0.0, which does `check` when asked whether it can start. Once started, it lets
    /// the keys wait for a second.
    fn upgrade(&self, check: &str) {
        let new = self.bin.with_file_name("new");
        let (asked, started) = (self.file("asked"), self.file("started"));
        executable(
            &new,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n\
                 --version) echo 'pooltime 99.0.0'; exit ;;\n\
                 *--start-check) echo \"$*\" >> '{}'; {check}; exit ;;\nesac\n\
                 echo \"$*\" >> '{}'\nsleep 1\nexec '{}' \"$@\"\n",
                asked.display(),
                started.display(),
                env!("CARGO_BIN_EXE_pooltime"),
            ),
        );
        std::fs::rename(new, &self.bin).unwrap();
    }

    async fn asked(&mut self) {
        let at = self.file("asked");
        for _ in 0..1_500 {
            self.v.read();
            if at.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the new version was never asked");
    }

    /// What it was started with, a line each time.
    fn started(&self) -> String {
        std::fs::read_to_string(self.file("started")).unwrap_or_default()
    }

    /// Longer than the view waits before it starts itself again.
    async fn a_while(&mut self) {
        for _ in 0..350 {
            self.v.read();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// It quits as ever, and leaves the terminal as it found it.
    async fn quits(&mut self) {
        self.v.keys(b"\x1a");
        assert!(self.v.ends().await);
        self.v.read();
        assert!(!self.v.screen.screen().alternate_screen());
        assert!(!self.v.screen.screen().hide_cursor());
        use std::os::fd::AsRawFd;
        let fd = self.v.terminal.as_ref().unwrap().as_raw_fd();
        // SAFETY: a zeroed termios is a valid one, and this fills it from a terminal of ours.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(fd, &mut t) }, 0);
        let cooked = libc::ICANON | libc::ECHO | libc::ISIG;
        assert_eq!(t.c_lflag & cooked, cooked, "no longer raw");
        let left: Vec<_> = std::fs::read_dir(self.file("fleet"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("view-restart"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_view_starts_the_new_version_once_nothing_is_typed() {
    let mut i = Installed::start().await;
    // The name on the row under the cursor.
    let on = |i: &Installed| {
        let text = i.v.screen.screen().contents();
        let row = text
            .lines()
            .find(|l| l.starts_with("❯ ") && l.contains("the "));
        row.and_then(|r| r.split_whitespace().nth(3).map(str::to_owned))
    };
    let first = on(&i);
    i.v.keys(b"\x1b[B");
    let asked = std::time::Instant::now();
    while on(&i) == first {
        assert!(asked.elapsed() < LONG, "the cursor stays");
        i.v.read();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let row = on(&i).expect("a row under the cursor");

    i.v.keys(b"half a task");
    i.v.shows("half a task").await;
    i.upgrade("true");
    i.asked().await;
    i.a_while().await;
    assert_eq!(i.started(), "", "not while something is typed");
    i.v.shows("half a task").await;

    // Taken away with ctrl+u, which ctrl+y undoes.
    i.v.keys(b"\x15");
    i.v.shows(LINE).await;
    // The list may come a moment after the line.
    i.v.shows("the three").await;
    assert_eq!(on(&i), Some(row));
    i.v.keys(b"\x19");
    i.v.shows("half a task").await;
    i.v.keys(b"\x15");
    // What runs is still older than what is installed: that is no reason to try again.
    i.a_while().await;
    assert_eq!(i.started(), "view\n");
    i.quits().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_session_stays_open_and_the_list_after_it_is_the_new_versions() {
    let mut i = Installed::start().await;
    i.v.keys(b"\r");
    i.v.shows("THE SESSION").await;
    i.upgrade("true");
    i.asked().await;
    assert_eq!(i.started(), "");
    i.v.shows("THE SESSION").await;
    i.v.keys(b"\x1d");
    i.v.shows(LINE).await;
    assert_eq!(i.started(), "view\n");
    i.quits().await;
}

/// Keys pressed while neither version reads them are for the new one, as they were pressed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keys_pressed_meanwhile_reach_the_new_version() {
    let mut i = Installed::start().await;
    i.upgrade("true");
    let asked = std::time::Instant::now();
    while i.started().is_empty() {
        assert!(asked.elapsed() < LONG, "the new version never started");
        i.v.read();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The terminal still marks a paste as one, or its line ends would send it.
    assert!(i.v.screen.screen().bracketed_paste());
    // ctrl+c, which would end a program on a terminal that isn't raw, then a paste.
    i.v.keys(b"\x03\x1b[200~line one\nline two\x1b[201~");
    i.v.shows(LINE).await;
    i.v.shows("line two").await;
    i.v.shows("enter to create").await;
    let text = i.v.screen.screen().contents();
    assert!(text.contains("❯ line one"), "{text}");
    i.quits().await;
}

/// Not while the owner answers a permission prompt, and nothing is picked in the one after that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_is_answered_before_the_new_version_starts() {
    let mut i = Installed::start().await;
    let mut asks = session("desk", "asks", "claude");
    asks.info.state = SessionState::Blocked;
    asks.info.status = Some(SessionStatus::Waiting);
    asks.info.waiting_for = Some("permission prompt".into());
    asks.info.prompt_hooks = vec!["p-1".into()];
    let list = Snapshot {
        machines: vec![MachineInfo {
            name: "desk".into(),
            online: true,
            capabilities: vec![capability::PROMPT_ANSWERS.into()],
            ..Default::default()
        }],
        sessions: vec![asks],
        server_capabilities: vec![server_capability::PROMPT_ANSWERS.into()],
        ..Default::default()
    };
    i.lists.send(list.clone()).unwrap();
    i.v.shows("Allow once").await;
    // In with space, which picks nothing.
    i.v.keys(b" ");
    i.v.shows("↓ to choose").await;
    i.v.keys(b"\x1b[B");
    i.v.shows("❯ Allow once").await;
    i.upgrade("true");
    i.asked().await;
    i.a_while().await;
    assert_eq!(i.started(), "", "not while the owner is in the box");
    i.v.shows("❯ Allow once").await;
    i.v.keys(b"\x1b");
    i.v.shows("tab to answer").await;
    i.v.shows(LINE).await;
    assert_eq!(i.started(), "view\n");
    // That gets the first list from this server.
    i.v.shows("the three").await;
    i.lists.send(list).unwrap();
    i.v.shows("  Allow once").await;
    i.quits().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_view_that_cannot_read_the_servers_list_moves_too() {
    let mut i = Installed::at(true, "connecting to the fleet server").await;
    i.upgrade("true");
    i.v.shows(LINE).await;
    assert_eq!(i.started(), "view\n");
    i.quits().await;
}

/// A build of the owner's own in the installed one's place, whatever its version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_that_is_no_release_is_no_upgrade() {
    let mut i = Installed::start().await;
    i.upgrade("exit 3");
    i.asked().await;
    i.a_while().await;
    assert_eq!(i.started(), "");
    let text = i.v.screen.screen().contents();
    assert!(!text.contains(LINE), "{text}");
    i.quits().await;
}

/// A version that says it can't take over, and one that then can't be run after all: the view
/// goes on as it is and says to open it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_that_cannot_take_over_leaves_the_view_up() {
    let case = async |check| {
        let mut i = Installed::start().await;
        i.upgrade(check);
        i.v.shows(LINE).await;
        i.v.keys(b"still here");
        i.v.shows("still here").await;
        assert_eq!(i.started(), "");
        i.quits().await;
    };
    tokio::join!(case("exit 2"), case("chmod 644 \"$0\""));
}
