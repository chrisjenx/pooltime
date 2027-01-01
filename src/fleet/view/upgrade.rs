//! An upgrade under an open view: the installed `pooltime` is a newer version than the one that
//! runs. Once the owner is at the list with nothing typed, open or on its way, the view starts the
//! new version in its own place: same process, same terminal, same cursor, folds and filter
//! ([`Kept`]). When the new version can't take over, the header says to open the view again.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::app::App;
use super::model::{GroupKey, ProfileFilter, RowId, ViewMode};
use super::presence;
use crate::cli::update::{install_method, installed_bin, this_install, Method};
use crate::util::now_ms;
use crate::version::Version;

/// How often the installed binary is looked at.
const EVERY: Duration = Duration::from_secs(2);
/// How often a binary that doesn't answer is asked before it is left alone until it changes.
const TRIES: u8 = 3;
/// How long the new version has to say that it can start.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// Without a key for this long the owner isn't in the middle of something.
pub(super) const STILL: Duration = Duration::from_secs(2);
/// How long the frame of the version before stays up while the list comes.
pub(super) const FRAME_KEPT: Duration = Duration::from_secs(3);
/// What was handed over longer ago than this was for another process.
const FRESH_MS: u64 = 60_000;

/// What is known of the installed version, when that is newer than this one.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Newer {
    /// It can take over.
    Ready { version: String, print: Print },
    /// It can't: only the owner can start it.
    Reopen { version: String },
}

/// Which file is installed.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Print {
    at: PathBuf,
    id: (u64, u64),
    len: u64,
    changed: (i64, i64),
}

impl Print {
    /// `None` while there is none, as in the middle of an upgrade.
    fn of(bin: &Path) -> Option<Print> {
        let at = bin.canonicalize().ok()?;
        let m = std::fs::metadata(&at).ok()?;
        Some(Print {
            at,
            id: (m.dev(), m.ino()),
            len: m.len(),
            changed: (m.mtime(), m.mtime_nsec()),
        })
    }
}

/// What an installed binary says of itself.
#[derive(Clone, Debug, PartialEq)]
enum Answer {
    /// It doesn't run (yet).
    Nothing,
    /// No version pooltime installed here (a development build put there).
    NotInstalled,
    Is {
        version: Version,
        starts: bool,
    },
}

/// Follows what is installed.
struct Watch {
    own: Version,
    /// A version that was started and isn't what runs now: starting it again would do no better.
    failed: Option<Version>,
    /// The file as it was last time.
    seen: Option<Print>,
    /// The file already judged.
    judged: Option<Print>,
    tries: u8,
}

impl Watch {
    /// With the file as it is now: what the view is to know from here on, when that changed. A
    /// file is asked only once it stayed the same for a round, so never one half written.
    fn look(
        &mut self,
        now: Option<Print>,
        ask: impl FnOnce(&Path) -> Answer,
    ) -> Option<Option<Newer>> {
        let same = self.seen == now;
        self.seen = now;
        if !same {
            self.tries = 0;
            return None;
        }
        let print = self
            .seen
            .clone()
            .filter(|p| self.judged.as_ref() != Some(p))?;
        let newer = match ask(&print.at) {
            Answer::Nothing => {
                self.tries += 1;
                if self.tries < TRIES {
                    return None;
                }
                None
            }
            Answer::Is { version, starts } if version > self.own => {
                let starts = starts && self.failed.as_ref().is_none_or(|f| version > *f);
                let version = version.to_string();
                Some(match starts {
                    true => Newer::Ready {
                        version,
                        print: print.clone(),
                    },
                    false => Newer::Reopen { version },
                })
            }
            Answer::Is { .. } | Answer::NotInstalled => None,
        };
        self.judged = Some(print);
        Some(newer)
    }
}

fn installed(m: &Method) -> bool {
    matches!(
        m,
        Method::Homebrew { .. } | Method::Script { .. } | Method::ReadOnly { .. }
    )
}

fn own_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate's own version")
}

/// The arguments this view was started with.
fn own_args() -> impl Iterator<Item = std::ffi::OsString> {
    std::env::args_os().skip(1)
}

fn ask(at: &Path) -> Answer {
    if !installed(&install_method(at)) {
        return Answer::NotInstalled;
    }
    match crate::release::probe_version(at) {
        None => Answer::Nothing,
        Some(version) if version <= own_version() => Answer::Is {
            version,
            starts: false,
        },
        Some(version) => match start_code(at) {
            Some(NO_RELEASE) => Answer::NotInstalled,
            code => Answer::Is {
                version,
                starts: code == Some(0),
            },
        },
    }
}

/// What `--start-check` exits with when it is no release: a build put in an installed one's place
/// is no upgrade.
const NO_RELEASE: i32 = 3;

/// The answer to `--start-check`, once this version has read its arguments; `load` reads its
/// settings.
pub fn start_check(load: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<i32> {
    // Set by the release workflow, whose smoke test sees to it that it is.
    if option_env!("POOLTIME_RELEASE_BUILD").is_none() {
        return Ok(NO_RELEASE);
    }
    load().map(|()| 0)
}

/// The exit code of `bin` asked whether it takes this view's arguments and settings.
fn start_code(bin: &Path) -> Option<i32> {
    let child = Command::new(bin)
        .args(own_args())
        .arg("--start-check")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    child
        .and_then(|mut c| {
            crate::util::wait_with_deadline(&mut c, CHECK_TIMEOUT, Duration::from_millis(20))
        })
        .ok()
        .flatten()?
        .code()
}

/// Tell `newer` what is installed, for as long as it takes that; `before` is what this view was
/// started again with. Returns the path upgrades replace; `None` for a build of the owner's own, which nothing upgrades.
pub(super) fn watch(
    before: Option<&Handover>,
    newer: impl Fn(Option<Newer>) -> bool + Send + 'static,
) -> Option<PathBuf> {
    let (exe, method) = this_install().ok()?;
    if !installed(&method) {
        return None;
    }
    let bin = installed_bin(&method, &exe);
    let path = bin.clone();
    let failed = before.and_then(Handover::failed);
    std::thread::spawn(move || {
        let mut w = Watch {
            own: own_version(),
            failed,
            seen: None,
            judged: None,
            tries: 0,
        };
        loop {
            if w.look(Print::of(&path), ask).is_some_and(|n| !newer(n)) {
                return;
            }
            std::thread::sleep(EVERY);
        }
    });
    Some(bin)
}

/// Pasted images, by the number their text names them with.
type Images = Vec<(u32, PathBuf)>;

/// What the owner finds again after the restart. Read by a newer version than wrote it: a part it
/// can't read is left out, never the rest.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Kept {
    #[serde(deserialize_with = "readable")]
    pub selected: Option<RowId>,
    /// The cursor's place in the list, for when its row is gone.
    #[serde(deserialize_with = "readable")]
    pub index: usize,
    #[serde(deserialize_with = "readable")]
    pub mode: ViewMode,
    #[serde(deserialize_with = "readable_each")]
    pub folded: Vec<GroupKey>,
    #[serde(deserialize_with = "readable")]
    pub find: String,
    #[serde(deserialize_with = "readable")]
    pub profile: Option<ProfileFilter>,
    /// What ctrl+y brings back in the prompt and in a reply, with the images it names.
    #[serde(deserialize_with = "readable")]
    pub cut: (String, String),
    #[serde(deserialize_with = "readable")]
    pub images: (Images, Images),
    /// The footer says that.
    #[serde(deserialize_with = "readable")]
    pub cleared: bool,
    /// The folders each session was seen to work in ([`App::ask_places`]). Nothing else goes over of a
    /// permission prompt: it is read anew, and what was sent isn't sent again.
    #[serde(deserialize_with = "readable")]
    pub places: HashMap<String, HashSet<String>>,
    /// The replies that were begun, by session.
    #[serde(deserialize_with = "readable")]
    pub replies: HashMap<String, super::replies::Kept>,
}

fn readable<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value(v).unwrap_or_default())
}

fn readable_each<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    let all: Vec<Value> = readable(d)?;
    Ok(all
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

/// What a view hands to the version that takes its place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Handover {
    /// When (ms).
    at: u64,
    /// The version that was to start.
    to: String,
    pub(super) kept: Kept,
    #[serde(deserialize_with = "readable")]
    pub(super) presence: Option<presence::Before>,
    /// How the terminal was before the first view ([`TERMINAL`]), in hex.
    terminal: String,
}

/// How the terminal was before the view, which is not what it is when the version before leaves it
/// raw.
static TERMINAL: OnceLock<libc::termios> = OnceLock::new();

/// Note how the terminal is, unless the version before said how it was. Before raw mode.
pub(super) fn note_terminal() {
    // SAFETY: a zeroed termios is a valid one, and this fills it.
    let now = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(0, &mut t) == 0).then_some(t)
    };
    if let Some(t) = now {
        let _ = TERMINAL.set(t);
    }
}

pub(super) fn terminal_known() -> bool {
    TERMINAL.get().is_some()
}

/// Put it back.
pub(super) fn restore_terminal() {
    if let Some(t) = TERMINAL.get() {
        // SAFETY: a termios read from this terminal.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
    }
}

fn termios_hex(t: &libc::termios) -> String {
    // SAFETY: a termios is plain integers, and one read by `tcgetattr` into zeroes has every byte
    // set.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(t).cast::<u8>(),
            size_of::<libc::termios>(),
        )
    };
    hex::encode(bytes)
}

fn termios_from(text: &str) -> Option<libc::termios> {
    let bytes = hex::decode(text).ok()?;
    // SAFETY: as many bytes as it has, and any are a valid one.
    (bytes.len() == size_of::<libc::termios>())
        .then(|| unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) })
}

/// Whether the terminal still shows the screen of the version before.
static SCREEN_KEPT: AtomicBool = AtomicBool::new(false);

/// Whether the screen of the version before is up; asked once, by what takes it over.
pub(super) fn take_screen() -> bool {
    SCREEN_KEPT.swap(false, Ordering::Relaxed)
}

/// Gives the terminal back when the view ends before it took the screen over.
pub struct GiveBack;

impl Drop for GiveBack {
    fn drop(&mut self) {
        if take_screen() {
            restore_terminal();
            let _ = crossterm::execute!(
                std::io::stdout(),
                crossterm::event::DisableBracketedPaste,
                crossterm::event::PopKeyboardEnhancementFlags,
                crossterm::style::Print(super::GIVE_TITLE_BACK),
                crossterm::terminal::LeaveAlternateScreen,
                crossterm::cursor::Show
            );
        }
    }
}

const PREFIX: &str = "view-restart-";

/// The process stays the same one, so its id says whose this is.
fn file(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{PREFIX}{pid}.json"))
}

/// What the version before left for this process, if it started this one in its place.
pub fn take(dir: &Path) -> Option<Handover> {
    let h = take_from(dir, std::process::id(), now_ms())?;
    if let Some(t) = termios_from(&h.terminal) {
        let _ = TERMINAL.set(t);
    }
    SCREEN_KEPT.store(true, Ordering::Relaxed);
    Some(h)
}

fn take_from(dir: &Path, pid: u32, now: u64) -> Option<Handover> {
    let own = file(dir, pid);
    let read = std::fs::read(&own).ok();
    let _ = std::fs::remove_file(&own);
    sweep(dir);
    let h: Handover = serde_json::from_slice(&read?).ok()?;
    (now.saturating_sub(h.at) < FRESH_MS).then_some(h)
}

/// Remove what a version that never started has left.
fn sweep(dir: &Path) {
    let old = |e: &std::fs::DirEntry| {
        let age = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()?
            .elapsed()
            .ok()?;
        Some(age.as_millis() as u64 > FRESH_MS)
    };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with(PREFIX) && old(&e) == Some(true) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

impl Handover {
    /// The version that was to start, when that is newer than the one that did.
    fn failed(&self) -> Option<Version> {
        Version::parse(&self.to).filter(|to| *to > own_version())
    }

    /// Put what was kept in `app`, which says so when it isn't the version that was to start.
    pub(super) fn into_app(self, app: &mut App) {
        app.newer = self.failed().map(|v| Newer::Reopen {
            version: v.to_string(),
        });
        app.restore(self.kept);
    }
}

/// Whether `bin` is still the file that was asked.
pub(super) fn unchanged(bin: &Path, print: &Print) -> bool {
    Print::of(bin).as_ref() == Some(print)
}

/// Start `bin`, version `to`, in this process's place, with `kept` for it to go on from. Only
/// returns when that failed.
pub(super) fn start(bin: &Path, dir: &Path, to: &str, kept: Kept) -> std::io::Error {
    let h = Handover {
        at: now_ms(),
        to: to.to_owned(),
        kept,
        presence: Some(presence::before()),
        terminal: TERMINAL.get().map(termios_hex).unwrap_or_default(),
    };
    let at = file(dir, std::process::id());
    let written = serde_json::to_vec(&h)
        .map_err(std::io::Error::other)
        .and_then(|text| crate::fsutil::atomic_write(&at, &text, 0o600));
    if let Err(e) = written {
        return e;
    }
    let e = Command::new(bin).args(own_args()).exec();
    let _ = std::fs::remove_file(&at);
    // SAFETY: a plain call. A failed `exec` leaves this at its default, which would end the view
    // on the first write to a closed connection.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    e
}

/// Runs the view's requests, and knows whether any is still on its way.
#[derive(Clone)]
pub(super) struct Tasks {
    rt: tokio::runtime::Handle,
    going: std::sync::Arc<()>,
}

impl From<tokio::runtime::Handle> for Tasks {
    fn from(rt: tokio::runtime::Handle) -> Tasks {
        Tasks {
            rt,
            going: Default::default(),
        }
    }
}

impl Tasks {
    pub(super) fn spawn<F>(&self, f: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let going = self.going.clone();
        self.rt.spawn(async move {
            let _going = going;
            f.await
        })
    }

    pub(super) fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        self.rt.block_on(f)
    }

    /// None is on its way: what each had to say is in the view's inbox.
    pub(super) fn idle(&self) -> bool {
        std::sync::Arc::strong_count(&self.going) == 1
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::Group;
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    fn print(n: u64) -> Option<Print> {
        Some(Print {
            at: "/opt/bin/pooltime".into(),
            id: (1, n),
            len: 10,
            changed: (n as i64, 0),
        })
    }

    fn watch() -> Watch {
        Watch {
            own: v("1.76.0"),
            failed: None,
            seen: None,
            judged: None,
            tries: 0,
        }
    }

    fn is(version: &str, starts: bool) -> Answer {
        Answer::Is {
            version: v(version),
            starts,
        }
    }

    /// What two rounds with `answer` say.
    fn said(answer: Answer) -> Option<Option<Newer>> {
        let mut w = watch();
        assert_eq!(w.look(print(1), |_| panic!("asked at once")), None);
        w.look(print(1), |_| answer)
    }

    #[test]
    fn only_a_newer_installed_version_counts() {
        let ready = Newer::Ready {
            version: "1.77.0".into(),
            print: print(1).unwrap(),
        };
        let reopen = Newer::Reopen {
            version: "1.77.0".into(),
        };
        for (answer, newer) in [
            (is("1.77.0", true), Some(ready)),
            (is("1.77.0", false), Some(reopen)),
            (is("1.76.0", true), None),
            (is("1.75.9", true), None),
            (Answer::NotInstalled, None),
        ] {
            assert_eq!(said(answer.clone()), Some(newer), "{answer:?}");
        }
    }

    #[test]
    fn a_file_is_asked_once_when_it_no_longer_changes() {
        let mut w = watch();
        let never = |_: &Path| panic!("asked");
        assert_eq!(w.look(print(1), never), None);
        assert_eq!(w.look(None, never), None, "in the middle of an upgrade");
        assert_eq!(w.look(None, never), None);
        assert_eq!(w.look(print(2), never), None);
        assert_eq!(w.look(print(3), never), None, "still being written");
        assert!(matches!(
            w.look(print(3), |_| is("1.77.0", true)),
            Some(Some(Newer::Ready { .. }))
        ));
        assert_eq!(w.look(print(3), never), None, "judged");
        // Rolled back: nothing newer any more.
        assert_eq!(w.look(print(4), never), None);
        assert_eq!(w.look(print(4), |_| is("1.76.0", true)), Some(None));
    }

    #[test]
    fn one_that_does_not_run_is_asked_a_few_times() {
        let mut w = watch();
        w.look(print(1), |_| unreachable!());
        assert_eq!(w.look(print(1), |_| Answer::Nothing), None);
        assert_eq!(w.look(print(1), |_| Answer::Nothing), None);
        assert_eq!(w.look(print(1), |_| Answer::Nothing), Some(None));
        assert_eq!(w.look(print(1), |_| panic!("asked again")), None);
    }

    #[test]
    fn a_version_that_was_started_in_vain_is_not_started_again() {
        for (version, again) in [("1.77.0", false), ("1.78.0", true)] {
            let mut w = watch();
            w.failed = Some(v("1.77.0"));
            w.look(print(1), |_| unreachable!());
            let newer = w.look(print(1), |_| is(version, true)).flatten();
            assert_eq!(matches!(newer, Some(Newer::Ready { .. })), again);
            assert!(newer.is_some(), "it is still said");
        }
    }

    #[test]
    fn a_build_in_a_target_folder_is_not_installed() {
        assert_eq!(
            ask(Path::new("/src/pooltime/target/release/pooltime")),
            Answer::NotInstalled
        );
    }

    fn handed() -> Handover {
        Handover {
            at: 1_000,
            to: "1.77.0".into(),
            kept: Kept {
                selected: Some(RowId::session("s-1")),
                index: 3,
                mode: ViewMode::Folder,
                folded: vec![
                    GroupKey::State(Group::Working),
                    GroupKey::Folder {
                        machine: "mini".into(),
                        dir: "/x".into(),
                    },
                ],
                find: "abc".into(),
                profile: Some(ProfileFilter::Only("claude-work".into())),
                cut: ("half a task".into(), String::new()),
                images: (vec![(1, "/tmp/a.png".into())], Vec::new()),
                cleared: true,
                places: HashMap::from([("s-1".into(), HashSet::from(["/x".into()]))]),
                replies: HashMap::from([(
                    "s-1".into(),
                    crate::fleet::view::replies::Kept {
                        text: "yes".into(),
                        ..Default::default()
                    },
                )]),
            },
            presence: None,
            terminal: String::new(),
        }
    }

    #[test]
    fn a_handover_is_read_once_by_its_own_process_while_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let write = || {
            let text = serde_json::to_vec(&handed()).unwrap();
            std::fs::write(file(dir.path(), 7), text).unwrap();
        };
        write();
        assert_eq!(take_from(dir.path(), 8, 2_000), None, "another view's");
        assert_eq!(take_from(dir.path(), 7, 2_000), Some(handed()));
        assert_eq!(take_from(dir.path(), 7, 2_000), None);
        write();
        assert_eq!(take_from(dir.path(), 7, 1_000 + FRESH_MS), None);
        assert!(!file(dir.path(), 7).exists());
    }

    #[test]
    fn a_terminals_settings_are_handed_over_whole() {
        // SAFETY: a zeroed termios is a valid one.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        t.c_lflag = libc::ECHO | libc::ICANON;
        t.c_cc[libc::VINTR] = 3;
        let back = termios_from(&termios_hex(&t)).unwrap();
        assert_eq!((back.c_lflag, back.c_cc), (t.c_lflag, t.c_cc));
        assert!(termios_from("00").is_none() && termios_from("").is_none());
    }

    #[test]
    fn what_a_later_version_cannot_read_costs_only_that() {
        let mut all = serde_json::to_value(handed()).unwrap();
        all["kept"]["mode"] = "Gone".into();
        all["kept"]["folded"][0] = serde_json::json!({"State": "Gone"});
        all["presence"] = 5.into();
        let mut want = handed();
        want.kept.mode = ViewMode::State;
        want.kept.folded.remove(0);
        assert_eq!(serde_json::from_value::<Handover>(all).unwrap(), want);
    }

    #[tokio::test]
    async fn tasks_are_idle_once_what_they_said_is_there() {
        let tasks = Tasks::from(tokio::runtime::Handle::current());
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        assert!(tasks.idle());
        let t = tasks.spawn(rx);
        assert!(!tasks.idle());
        tx.send(()).unwrap();
        t.await.unwrap().unwrap();
        assert!(tasks.idle());
    }
}
