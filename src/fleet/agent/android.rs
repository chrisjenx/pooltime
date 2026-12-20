//! `fleet_show_app` on its target: install an `.apk` another machine sent into this machine's
//! Android emulator and launch it, starting the emulator when none runs. (The iOS Simulator's
//! side is [`super::ios`], which shares this module's tool runner and one-at-a-time turn.)
//!
//! Every tool of the Android SDK is run with an argv, never through a shell here, each with a
//! time limit (its process group is killed past it). `adb shell` does hand its words to the
//! device's shell, so the package and activity names it gets are checked first
//! ([`valid_package`], [`valid_activity`]); the AVD name is checked too ([`valid_avd`]).

use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::fleet::proto::ShowAppOutcome;

/// The most output kept of one tool run.
const OUTPUT_MAX: u64 = 64 << 10;

/// How long each step may take.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// From starting an emulator to `sys.boot_completed`.
    pub boot: Duration,
    /// Between two looks at a booting emulator.
    pub poll: Duration,
    /// One quick tool call (`adb devices`, `aapt2 dump badging`, `am start`).
    pub call: Duration,
    /// `adb install`.
    pub install: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            boot: Duration::from_secs(180),
            poll: Duration::from_secs(2),
            call: Duration::from_secs(60),
            install: Duration::from_secs(300),
        }
    }
}

/// The Android SDK's folder: `$ANDROID_HOME`, then `$ANDROID_SDK_ROOT`, then
/// `~/Library/Android/sdk` (where Android Studio puts it on macOS); the first that is a folder.
pub fn sdk_dir(
    android_home: Option<&OsStr>,
    sdk_root: Option<&OsStr>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let studio = home.map(|h| h.join("Library/Android/sdk"));
    [
        android_home.map(PathBuf::from),
        sdk_root.map(PathBuf::from),
        studio,
    ]
    .into_iter()
    .flatten()
    .find(|d| d.is_absolute() && d.is_dir())
}

/// The SDK's tools this needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sdk {
    pub adb: PathBuf,
    pub emulator: Option<PathBuf>,
    /// The newest `build-tools/*/aapt2`.
    pub aapt2: Option<PathBuf>,
    pub apkanalyzer: Option<PathBuf>,
}

impl Sdk {
    /// The tools in SDK folder `dir`; `adb` must be there.
    pub fn find(dir: &Path) -> Result<Sdk, String> {
        let file = |p: PathBuf| p.is_file().then_some(p);
        let adb = file(dir.join("platform-tools/adb")).ok_or_else(|| {
            format!(
                "the Android SDK at {} has no platform-tools/adb; install the SDK Platform-Tools in Android Studio",
                dir.display()
            )
        })?;
        let mut tools: Vec<(Vec<u64>, PathBuf)> = std::fs::read_dir(dir.join("build-tools"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let version = e.file_name().to_string_lossy().into_owned();
                let key = version
                    .split(|c: char| !c.is_ascii_digit())
                    .filter_map(|n| n.parse().ok())
                    .collect();
                file(e.path().join("aapt2")).map(|p| (key, p))
            })
            .collect();
        tools.sort();
        Ok(Sdk {
            adb,
            emulator: file(dir.join("emulator/emulator")),
            aapt2: tools.pop().map(|(_, p)| p),
            apkanalyzer: file(dir.join("cmdline-tools/latest/bin/apkanalyzer")),
        })
    }
}

/// An Android package name: two or more dot-separated Java identifiers (ASCII).
pub fn valid_package(p: &str) -> bool {
    let parts: Vec<&str> = p.split('.').collect();
    p.len() <= 255 && parts.len() >= 2 && parts.iter().all(|s| java_identifier(s))
}

/// A launcher activity's class name as `am start -n` takes it: dot-separated Java identifiers,
/// maybe starting with a dot (relative to the package). No `$` (the device's shell would expand
/// it): such an activity is launched through `monkey` instead.
pub fn valid_activity(a: &str) -> bool {
    let rest = a.strip_prefix('.').unwrap_or(a);
    a.len() <= 255 && !rest.is_empty() && rest.split('.').all(java_identifier)
}

fn java_identifier(s: &str) -> bool {
    let mut b = s.bytes();
    b.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// An AVD name as the emulator takes it: letters, digits, `.`, `_` and `-`, not starting with
/// `-` or `.` (it is an argument of `-avd`).
pub fn valid_avd(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// The first emulator `adb devices` lists as ready (`emulator-5554\tdevice`).
pub fn first_emulator(devices: &str) -> Option<String> {
    devices.lines().find_map(|l| {
        let mut f = l.split_whitespace();
        let (serial, state) = (f.next()?, f.next()?);
        let plain = serial
            .strip_prefix("emulator-")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
        (plain && state == "device").then(|| serial.to_owned())
    })
}

/// The AVDs `emulator -list-avds` names (lines that are AVD names; it may print others).
pub fn avds(list: &str) -> Vec<String> {
    list.lines()
        .map(str::trim)
        .filter(|l| valid_avd(l))
        .map(str::to_owned)
        .collect()
}

/// The package and launchable activity in `aapt2 dump badging`'s output.
pub fn badging(out: &str) -> (Option<String>, Option<String>) {
    let value = |prefix: &str| {
        out.lines().find_map(|l| {
            let rest = l.strip_prefix(prefix)?;
            let start = rest.find("name='")? + "name='".len();
            let len = rest[start..].find('\'')?;
            Some(rest[start..start + len].to_owned())
        })
    };
    (value("package:"), value("launchable-activity:"))
}

/// One show-app at a time on this machine.
static SHOWING: AtomicBool = AtomicBool::new(false);

/// Holds [`SHOWING`] while a show-app runs.
pub struct Showing(());

impl Showing {
    /// The turn to show an app, unless one is being shown.
    pub fn take() -> Option<Showing> {
        SHOWING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Showing(()))
    }
}

impl Drop for Showing {
    fn drop(&mut self) {
        SHOWING.store(false, Ordering::Release);
    }
}

/// Install the app at `apk` into the running emulator, or one started from `avd` (or the first
/// AVD when empty), and launch it. Blocks for up to the [`Timing`]'s limits.
pub fn show(sdk: &Sdk, apk: &Path, avd: &str, t: &Timing) -> Result<ShowAppOutcome, String> {
    let (package, activity) = app_names(sdk, apk, t)?;
    // Starts adb's server, if it isn't running, with nothing of ours left open to it.
    let _ = run_quiet(&sdk.adb, &["start-server"], t.call);
    let devices = run(&sdk.adb, &["devices"], t.call)?;
    let (device, started_emulator) = match first_emulator(&devices.out) {
        Some(d) => (d, false),
        None => (start_emulator(sdk, avd, t)?, true),
    };
    let apk_arg = apk.as_os_str();
    let install = run(
        &sdk.adb,
        &[
            OsStr::new("-s"),
            OsStr::new(&device),
            OsStr::new("install"),
            OsStr::new("-r"),
            apk_arg,
        ],
        t.install,
    )?;
    if !install.ok || !install.out.contains("Success") {
        return Err(format!(
            "adb install into {device} failed: {}",
            last_words(&install.text())
        ));
    }
    let launched = match &activity {
        Some(a) => {
            let component = format!("{package}/{a}");
            run(
                &sdk.adb,
                &["-s", &device, "shell", "am", "start", "-n", &component],
                t.call,
            )
        }
        None => run(
            &sdk.adb,
            &[
                "-s",
                &device,
                "shell",
                "monkey",
                "-p",
                &package,
                "-c",
                "android.intent.category.LAUNCHER",
                "1",
            ],
            t.call,
        ),
    };
    match launched {
        Ok(r) if r.ok && !r.out.contains("Error") => {}
        Ok(r) => {
            return Err(format!(
                "installed {package} in {device}, but couldn't launch it: {}",
                last_words(&r.text())
            ))
        }
        Err(e) => {
            return Err(format!(
                "installed {package} in {device}, but couldn't launch it: {e}"
            ))
        }
    }
    Ok(ShowAppOutcome {
        package,
        device,
        started_emulator,
    })
}

/// The app's package (checked: it goes to the device's shell) and launcher activity (none when
/// unknown or not plain, for `monkey`), from `aapt2`, else `apkanalyzer` (package only).
fn app_names(sdk: &Sdk, apk: &Path, t: &Timing) -> Result<(String, Option<String>), String> {
    let (package, activity) = if let Some(aapt2) = &sdk.aapt2 {
        let r = run(
            aapt2,
            &[OsStr::new("dump"), OsStr::new("badging"), apk.as_os_str()],
            t.call,
        )?;
        if !r.ok {
            return Err(format!(
                "the app is not a readable .apk: {}",
                last_words(&r.text())
            ));
        }
        badging(&r.out)
    } else if let Some(analyzer) = &sdk.apkanalyzer {
        let r = run(
            analyzer,
            &[
                OsStr::new("manifest"),
                OsStr::new("application-id"),
                apk.as_os_str(),
            ],
            t.call,
        )?;
        if !r.ok {
            return Err(format!(
                "the app is not a readable .apk: {}",
                last_words(&r.text())
            ));
        }
        (Some(r.out.trim().to_owned()), None)
    } else {
        return Err(
            "can't read the app's package name: the Android SDK here has neither build-tools (aapt2) nor cmdline-tools (apkanalyzer); install one in Android Studio".into(),
        );
    };
    let package = package.unwrap_or_default();
    if !valid_package(&package) {
        return Err(format!(
            "the app's package name {:?} is not a plain Android package name; not installed",
            package.chars().take(80).collect::<String>()
        ));
    }
    Ok((package, activity.filter(|a| valid_activity(a))))
}

/// Start the emulator for `avd` (or the first AVD) detached, with its window, and wait until
/// it has booted; its serial.
fn start_emulator(sdk: &Sdk, avd: &str, t: &Timing) -> Result<String, String> {
    let emulator = sdk.emulator.as_ref().ok_or(
        "no Android emulator runs here and the SDK has no emulator/emulator; install the Android Emulator in Android Studio",
    )?;
    let list = run(emulator, &["-list-avds"], t.call)?;
    let known = avds(&list.out);
    let name = if avd.is_empty() {
        known.into_iter().next().ok_or(
            "no Android emulator (AVD) is set up on this machine; create one in Android Studio's Device Manager",
        )?
    } else if !valid_avd(avd) {
        return Err(format!(
            "[actions] android_avd {avd:?} is not an AVD name (letters, digits, . _ -)"
        ));
    } else if known.iter().any(|k| k == avd) {
        avd.to_owned()
    } else {
        return Err(format!(
            "[actions] android_avd names {avd}, which `emulator -list-avds` doesn't list"
        ));
    };
    let mut cmd = std::process::Command::new(emulator);
    cmd.arg("-avd")
        .arg(&name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own process group: it outlives this agent's restarts, and a kill of ours.
        .process_group(0);
    let mut child = crate::util::spawn_retrying(&mut cmd)
        .map_err(|e| format!("couldn't start the emulator {name}: {e}"))?;
    let booted = wait_for_boot(sdk, &mut child, &name, t);
    // Never left a zombie: whoever started it waits for it, off this thread.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    booted
}

/// Poll `adb` until an emulator is listed and `sys.boot_completed` is 1, for at most
/// [`Timing::boot`]; its serial. An emulator that exits first fails at once.
fn wait_for_boot(sdk: &Sdk, child: &mut Child, name: &str, t: &Timing) -> Result<String, String> {
    let deadline = Instant::now() + t.boot;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "the emulator {name} stopped before it booted ({status}); open it in Android Studio to see why"
            ));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let limit = t.call.min(left.max(Duration::from_millis(100)));
        if let Some(serial) = run(&sdk.adb, &["devices"], limit)
            .ok()
            .and_then(|d| first_emulator(&d.out))
        {
            let booted = run(
                &sdk.adb,
                &["-s", &serial, "shell", "getprop", "sys.boot_completed"],
                limit,
            )
            .is_ok_and(|r| r.ok && r.out.trim() == "1");
            if booted {
                return Ok(serial);
            }
        }
        if Instant::now() + t.poll >= deadline {
            return Err(format!(
                "the emulator {name} didn't finish booting in {} s; it is left running: try again once it is up",
                t.boot.as_secs()
            ));
        }
        std::thread::sleep(t.poll);
    }
}

/// A finished tool run.
pub(super) struct Ran {
    pub(super) ok: bool,
    pub(super) out: String,
    pub(super) err: String,
}

impl Ran {
    pub(super) fn text(&self) -> String {
        format!("{}\n{}", self.out, self.err)
    }
}

/// The last few non-empty lines of a tool's output, short, for an error.
pub(super) fn last_words(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" / ");
    let tail: String = tail.chars().filter(|c| !c.is_control()).take(300).collect();
    if tail.is_empty() {
        "it said nothing".into()
    } else {
        tail
    }
}

fn tool_name(prog: &Path) -> String {
    prog.file_name()
        .map_or_else(|| "a tool".into(), |n| n.to_string_lossy().into_owned())
}

/// Run `prog` with `args` (an argv: no shell), stdin closed, for at most `limit`: its process
/// group is killed past that. The output is cut at [`OUTPUT_MAX`].
pub(super) fn run<S: AsRef<OsStr>>(
    prog: &Path,
    args: &[S],
    limit: Duration,
) -> Result<Ran, String> {
    run_watched(prog, args, limit, &mut || Ok(()))
}

/// [`run`], calling `watch` every quarter second while the tool runs: when it answers an error,
/// the tool's process group is killed and that error is the answer.
pub(super) fn run_watched<S: AsRef<OsStr>>(
    prog: &Path,
    args: &[S],
    limit: Duration,
    watch: &mut dyn FnMut() -> Result<(), String>,
) -> Result<Ran, String> {
    let mut cmd = std::process::Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = crate::util::spawn_retrying(&mut cmd)
        .map_err(|e| format!("couldn't run {}: {e}", tool_name(prog)))?;
    let (tx, rx) = std::sync::mpsc::channel();
    for (i, pipe) in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .enumerate()
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = (&mut p).take(OUTPUT_MAX).read_to_end(&mut buf);
                // The rest is read and dropped, so the tool never blocks on a full pipe.
                let _ = std::io::copy(&mut p, &mut std::io::sink());
            }
            let _ = tx.send((i, buf));
        });
    }
    let deadline = Instant::now() + limit;
    let mut next_watch = Instant::now() + Duration::from_millis(250);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < deadline => {
                if Instant::now() >= next_watch {
                    next_watch = Instant::now() + Duration::from_millis(250);
                    if let Err(e) = watch() {
                        kill_group(&mut child);
                        return Err(e);
                    }
                }
                std::thread::sleep(Duration::from_millis(20))
            }
            other => {
                kill_group(&mut child);
                return Err(match other {
                    Err(e) => format!("{} failed: {e}", tool_name(prog)),
                    _ => format!(
                        "{} didn't finish in {} s",
                        tool_name(prog),
                        limit.as_secs_f32().ceil()
                    ),
                });
            }
        }
    };
    // A daemon the tool left behind may keep its pipes open: what came by then is enough.
    let (mut out, mut err) = (Vec::new(), Vec::new());
    for _ in 0..2 {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok((0, b)) => out = b,
            Ok((_, b)) => err = b,
            Err(_) => break,
        }
    }
    Ok(Ran {
        ok: status.success(),
        out: String::from_utf8_lossy(&out).into_owned(),
        err: String::from_utf8_lossy(&err).into_owned(),
    })
}

/// [`run`] with no output kept (nothing of ours is left open to what it starts).
pub(super) fn run_quiet(prog: &Path, args: &[&str], limit: Duration) -> Result<bool, String> {
    let mut cmd = std::process::Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let mut child = crate::util::spawn_retrying(&mut cmd)
        .map_err(|e| format!("couldn't run {}: {e}", tool_name(prog)))?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return Ok(s.success()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                kill_group(&mut child);
                return Err(format!("{} didn't finish", tool_name(prog)));
            }
        }
    }
}

/// Kill `child`'s process group (it leads one) and reap it.
fn kill_group(child: &mut Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: a plain syscall on a process group this process started.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Held by the tests that take [`Showing`] (one per process), so they don't see each
    /// other's turn.
    pub(crate) static SHOW_TESTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// A fake SDK whose tools are shell scripts logging their argv to `log` and answering from
    /// files in `state` (`booted`, `avds`, `badging`, `install`, `noboot`, `dies`).
    pub(crate) struct FakeSdk {
        dir: tempfile::TempDir,
    }

    impl FakeSdk {
        pub(crate) fn new() -> FakeSdk {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let st = root.join("state");
            std::fs::create_dir_all(&st).unwrap();
            let (s, log) = (st.display(), root.join("log"));
            let log = log.display();
            let adb = format!(
                r#"#!/bin/sh
echo "adb $*" >> "{log}"
case "$1" in
  start-server) exit 0 ;;
  devices)
    echo "List of devices attached"
    if [ -f "{s}/running" ]; then printf 'emulator-5554\tdevice\n'; fi
    echo ""; exit 0 ;;
  -s)
    shift 2
    case "$1" in
      shell)
        if [ "$2" = getprop ]; then
          if [ -f "{s}/booted" ]; then echo 1; else echo; fi
        else
          echo "Starting: Intent"
        fi ;;
      install)
        if [ -f "{s}/install" ]; then cat "{s}/install"; exit 1; fi
        echo "Performing Streamed Install"; echo "Success" ;;
    esac ;;
esac
"#
            );
            let emulator = format!(
                r#"#!/bin/sh
echo "emulator $*" >> "{log}"
if [ "$1" = "-list-avds" ]; then cat "{s}/avds" 2>/dev/null; exit 0; fi
if [ -f "{s}/dies" ]; then exit 3; fi
touch "{s}/running"
if [ ! -f "{s}/noboot" ]; then touch "{s}/booted"; fi
exec sleep 2
"#
            );
            let aapt2 = format!(
                r#"#!/bin/sh
echo "aapt2 $*" >> "{log}"
cat "{s}/badging"
"#
            );
            for (path, text) in [
                ("platform-tools/adb", adb),
                ("emulator/emulator", emulator),
                ("build-tools/34.0.0/aapt2", aapt2),
            ] {
                let p = root.join(path);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, text).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let f = FakeSdk { dir };
            f.set(
                "badging",
                "package: name='com.example.app' versionCode='1'\nlaunchable-activity: name='com.example.app.MainActivity'  label=''\n",
            );
            f.set("avds", "Pixel_8\nTablet\n");
            f
        }

        pub(crate) fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        pub(crate) fn set(&self, name: &str, text: &str) {
            std::fs::write(self.root().join("state").join(name), text).unwrap();
        }

        pub(crate) fn sdk(&self) -> Sdk {
            Sdk::find(&self.root()).unwrap()
        }

        pub(crate) fn log(&self) -> Vec<String> {
            std::fs::read_to_string(self.root().join("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        pub(crate) fn apk(&self) -> PathBuf {
            let p = self.root().join("a1234567890abcdef.apk");
            std::fs::write(&p, "apk").unwrap();
            p
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeSdk;
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_sdk_is_found_in_order() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        let home = d.path().join("home");
        std::fs::create_dir_all(home.join("Library/Android/sdk")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let studio = home.join("Library/Android/sdk");
        assert_eq!(
            sdk_dir(Some(a.as_os_str()), Some(b.as_os_str()), Some(&home)),
            Some(b.clone())
        );
        std::fs::create_dir_all(&a).unwrap();
        assert_eq!(
            sdk_dir(Some(a.as_os_str()), Some(b.as_os_str()), Some(&home)),
            Some(a)
        );
        assert_eq!(sdk_dir(None, None, Some(&home)), Some(studio));
        // A relative folder is never taken.
        assert_eq!(sdk_dir(Some(OsStr::new("sdk")), None, None), None);
    }

    #[test]
    fn names_that_reach_the_devices_shell_are_plain() {
        for ok in ["com.example.app", "a.b", "com.example_1.App"] {
            assert!(valid_package(ok), "{ok}");
        }
        for bad in [
            "",
            "app",
            "com..x",
            "com.1x",
            "com.x;reboot",
            "com.x $(id)",
            "com.x`id`",
            "-com.x",
            "com.x\nrm",
        ] {
            assert!(!valid_package(bad), "{bad:?}");
        }
        for ok in [".MainActivity", "com.example.app.Main", "Main"] {
            assert!(valid_activity(ok), "{ok}");
        }
        for bad in ["", ".", "a$b", "Main;id", "a b", "a/b", "..a"] {
            assert!(!valid_activity(bad), "{bad:?}");
        }
        for ok in ["Pixel_8_API_34", "Medium.Phone-2"] {
            assert!(valid_avd(ok), "{ok}");
        }
        for bad in ["", "-wipe-data", ".x", "a b", "a;b", "a/b"] {
            assert!(!valid_avd(bad), "{bad:?}");
        }
    }

    #[test]
    fn tool_outputs_are_read() {
        let devices = "List of devices attached\n0123abc\tdevice\nemulator-5556\toffline\nemulator-5554\tdevice\n\n";
        assert_eq!(first_emulator(devices).as_deref(), Some("emulator-5554"));
        assert_eq!(first_emulator("List of devices attached\n\n"), None);
        assert_eq!(
            avds("INFO    | Storing crashdata\nPixel_8\nTablet_API_34\n"),
            ["Pixel_8", "Tablet_API_34"]
        );
        let out = "package: name='com.example.app' versionCode='1' versionName='1.0'\nsdkVersion:'24'\nlaunchable-activity: name='com.example.app.MainActivity'  label='App' icon=''\n";
        assert_eq!(
            badging(out),
            (
                Some("com.example.app".into()),
                Some("com.example.app.MainActivity".into())
            )
        );
        assert_eq!(badging("nothing"), (None, None));
    }

    #[test]
    fn one_show_at_a_time() {
        let _turn = super::fake::SHOW_TESTS.blocking_lock();
        let a = Showing::take().expect("free");
        assert!(Showing::take().is_none());
        drop(a);
        assert!(Showing::take().is_some());
    }

    fn quick() -> Timing {
        Timing {
            boot: Duration::from_secs(10),
            poll: Duration::from_millis(50),
            call: Duration::from_secs(10),
            install: Duration::from_secs(10),
        }
    }

    #[test]
    fn sdk_tools_are_found() {
        let f = FakeSdk::new();
        let sdk = f.sdk();
        assert_eq!(sdk.adb, f.root().join("platform-tools/adb"));
        assert_eq!(sdk.aapt2, Some(f.root().join("build-tools/34.0.0/aapt2")));
        assert_eq!(sdk.apkanalyzer, None);
        let empty = tempfile::tempdir().unwrap();
        assert!(Sdk::find(empty.path())
            .unwrap_err()
            .contains("platform-tools/adb"));
    }

    #[test]
    fn an_app_goes_into_the_running_emulator() {
        let f = FakeSdk::new();
        f.set("running", "");
        f.set("booted", "");
        let apk = f.apk();
        let out = show(&f.sdk(), &apk, "", &quick()).unwrap();
        assert_eq!(
            out,
            ShowAppOutcome {
                package: "com.example.app".into(),
                device: "emulator-5554".into(),
                started_emulator: false,
            }
        );
        let log = f.log();
        assert!(!log.iter().any(|l| l.starts_with("emulator")), "{log:?}");
        assert!(
            log.contains(&format!(
                "adb -s emulator-5554 install -r {}",
                apk.display()
            )),
            "{log:?}"
        );
        assert!(
            log.contains(
                &"adb -s emulator-5554 shell am start -n com.example.app/com.example.app.MainActivity"
                    .to_owned()
            ),
            "{log:?}"
        );
    }

    #[test]
    fn with_no_emulator_running_one_starts_and_boots() {
        let f = FakeSdk::new();
        let out = show(&f.sdk(), &f.apk(), "Tablet", &quick()).unwrap();
        assert!(out.started_emulator);
        assert_eq!(out.device, "emulator-5554");
        let log = f.log();
        assert!(log.contains(&"emulator -avd Tablet".to_owned()), "{log:?}");
        // The first AVD when none is configured.
        let f = FakeSdk::new();
        show(&f.sdk(), &f.apk(), "", &quick()).unwrap();
        assert!(f.log().contains(&"emulator -avd Pixel_8".to_owned()));
    }

    #[test]
    fn avd_problems_are_said() {
        let f = FakeSdk::new();
        let e = show(&f.sdk(), &f.apk(), "-wipe-data", &quick()).unwrap_err();
        assert!(e.contains("is not an AVD name"), "{e}");
        let e = show(&f.sdk(), &f.apk(), "Nexus", &quick()).unwrap_err();
        assert!(e.contains("doesn't list"), "{e}");
        f.set("avds", "");
        let e = show(&f.sdk(), &f.apk(), "", &quick()).unwrap_err();
        assert!(e.contains("no Android emulator (AVD) is set up"), "{e}");
        assert!(
            !f.log().iter().any(|l| l.starts_with("emulator -avd")),
            "{:?}",
            f.log()
        );
    }

    #[test]
    fn an_emulator_that_never_boots_or_dies_fails_in_time() {
        let f = FakeSdk::new();
        f.set("noboot", "");
        let t = Timing {
            boot: Duration::from_millis(600),
            ..quick()
        };
        let started = Instant::now();
        let e = show(&f.sdk(), &f.apk(), "", &t).unwrap_err();
        assert!(e.contains("didn't finish booting"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!f.log().iter().any(|l| l.contains("install")));
        let f = FakeSdk::new();
        f.set("dies", "");
        let e = show(&f.sdk(), &f.apk(), "", &quick()).unwrap_err();
        assert!(e.contains("stopped before it booted"), "{e}");
    }

    #[test]
    fn a_package_name_that_would_reach_the_shell_is_refused_before_install() {
        let f = FakeSdk::new();
        f.set("running", "");
        f.set(
            "badging",
            "package: name='com.x;reboot' versionCode='1'\nlaunchable-activity: name='.Main'\n",
        );
        let e = show(&f.sdk(), &f.apk(), "", &quick()).unwrap_err();
        assert!(e.contains("not a plain Android package name"), "{e}");
        assert!(
            !f.log().iter().any(|l| l.contains("install")),
            "{:?}",
            f.log()
        );
    }

    #[test]
    fn an_unplain_activity_or_no_aapt2_launches_through_monkey() {
        let f = FakeSdk::new();
        f.set("running", "");
        f.set(
            "badging",
            "package: name='com.example.app'\nlaunchable-activity: name='com.example.app.Main$Inner'\n",
        );
        show(&f.sdk(), &f.apk(), "", &quick()).unwrap();
        let monkey = "adb -s emulator-5554 shell monkey -p com.example.app -c android.intent.category.LAUNCHER 1";
        assert!(f.log().contains(&monkey.to_owned()), "{:?}", f.log());
        // Neither aapt2 nor apkanalyzer: the package can't be known.
        let mut sdk = f.sdk();
        sdk.aapt2 = None;
        let e = show(&sdk, &f.apk(), "", &quick()).unwrap_err();
        assert!(e.contains("neither build-tools"), "{e}");
    }

    #[test]
    fn a_failed_install_says_why() {
        let f = FakeSdk::new();
        f.set("running", "");
        f.set(
            "install",
            "Performing Streamed Install\nadb: failed to install: Failure [INSTALL_FAILED_OLDER_SDK]\n",
        );
        let e = show(&f.sdk(), &f.apk(), "", &quick()).unwrap_err();
        assert!(e.contains("INSTALL_FAILED_OLDER_SDK"), "{e}");
        assert!(!f.log().iter().any(|l| l.contains("am start")));
    }

    #[test]
    fn a_tool_with_much_output_is_read_to_its_end() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chatty");
        std::fs::write(
            &p,
            "#!/bin/sh\nhead -c 300000 /dev/zero | tr '\\0' x\necho\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        let r = run(&p, &["x"], Duration::from_secs(10)).unwrap();
        assert!(r.ok);
        assert_eq!(r.out.len() as u64, OUTPUT_MAX);
    }

    #[test]
    fn a_hung_tool_is_killed_at_its_limit() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("hang");
        std::fs::write(&p, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        let e = run(&p, &["x"], Duration::from_millis(300)).err().unwrap();
        assert!(e.contains("didn't finish"), "{e}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
