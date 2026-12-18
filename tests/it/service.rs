//! Task 31: the launchd / systemd user service. Render functions are pure, so their snapshots run
//! on every platform; the install/uninstall flows run against a recording runner or a PATH shim
//! that stands in for `launchctl` / `systemctl`. Nothing here touches the real `$HOME`, the real
//! `~/Library/LaunchAgents` or `~/.config`, or the real service managers.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use pooltime::claude_code::{apply, is_connected, profile_of, EnvBlock, Pins, Profile};
use pooltime::cli::service::{install, run_with, Ask, InstallArgs, ServiceCmd};
use pooltime::config::{Config, Paths, ProfileRef};
use pooltime::service::upgrade::Live;
use pooltime::service::{
    launchd, render_launchd_plist, render_systemd_unit, restart, stable_bin, systemd,
    systemd::ExecReloadUpgrade, Backend, CmdOutput, Env, Restarted, Runner, Timing,
};
use pooltime::supervisor::proto::{RestartResult, SupervisorState, UpgradeResult};
use serde_json::{json, Value};

use crate::support::shims::service_shims;

fn fake_paths() -> Paths {
    Paths::under(Path::new("/Users/test/.pooltime"))
}

#[test]
fn plist_snapshot() {
    insta::assert_snapshot!(render_launchd_plist(
        Path::new("/usr/local/bin/pooltime"),
        &fake_paths()
    ));
}

#[test]
fn the_plist_runs_the_daemon_as_an_interactive_job() {
    // launchd runs a job without `ProcessType` at a lower priority (20, not 31).
    let plist = render_launchd_plist(Path::new("/usr/local/bin/pooltime"), &fake_paths());
    assert!(plist.contains("<key>ProcessType</key>\n  <string>Interactive</string>"));
}

#[test]
fn systemd_unit_snapshot() {
    insta::assert_snapshot!(render_systemd_unit(
        Path::new("/usr/local/bin/pooltime"),
        &fake_paths()
    ));
}

#[test]
fn cellar_path_maps_to_stable_symlink() {
    let cellar = |p: &str| stable_bin(Path::new(p));
    assert_eq!(
        cellar("/opt/homebrew/Cellar/pooltime/0.1.0/bin/pooltime"),
        PathBuf::from("/opt/homebrew/bin/pooltime")
    );
    assert_eq!(
        cellar("/home/linuxbrew/.linuxbrew/Cellar/pooltime/1.2.3_1/bin/pooltime"),
        PathBuf::from("/home/linuxbrew/.linuxbrew/bin/pooltime")
    );
    // Anything else is left alone.
    for p in [
        "/usr/local/bin/pooltime",
        "/Users/x/.cargo/bin/pooltime",
        "/opt/homebrew/Cellar/other/1.0/bin/pooltime",
        "/opt/homebrew/Cellar/pooltime/0.1.0/libexec/pooltime",
        "/Users/x/Cellar/pooltime",
    ] {
        assert_eq!(cellar(p), PathBuf::from(p), "{p}");
    }
    // Both renderers use it.
    let cellar_bin = Path::new("/opt/homebrew/Cellar/pooltime/0.1.0/bin/pooltime");
    assert!(render_launchd_plist(cellar_bin, &fake_paths())
        .contains("<string>/opt/homebrew/bin/pooltime</string>"));
    assert!(render_systemd_unit(cellar_bin, &fake_paths())
        .contains("ExecStart=/opt/homebrew/bin/pooltime serve --supervise\n"));
}

#[test]
fn plist_escapes_xml_and_unit_quotes_spaces() {
    let paths = Paths::under(Path::new("/Users/a & b/<pool>/.pooltime"));
    let plist = render_launchd_plist(Path::new("/opt/x y/pooltime"), &paths);
    assert!(plist.contains("<string>/Users/a &amp; b/&lt;pool&gt;/.pooltime</string>"));
    assert!(plist.contains("<string>/opt/x y/pooltime</string>"));
    assert!(!plist.contains("a & b"));

    let paths = Paths::under(Path::new("/home/a b/.pool\"time%"));
    let unit = render_systemd_unit(Path::new("/opt/x y/pooltime"), &paths);
    assert!(
        unit.contains("ExecStart=\"/opt/x y/pooltime\" serve --supervise\n"),
        "{unit}"
    );
    assert!(
        unit.contains("Environment=\"POOLTIME_HOME=/home/a b/.pool\\\"time%%\"\n"),
        "{unit}"
    );
}

// ---- recording runner -------------------------------------------------------------------------

/// A scripted `launchctl` / `systemctl`: records every call and models whether the job is loaded
/// (launchd) or active (systemd).
#[derive(Default)]
struct Rec {
    calls: Mutex<Vec<String>>,
    /// Command prefixes that fail with exit 1 / stderr "boom" and change no state.
    fail: Vec<&'static str>,
    /// launchd: the job is loaded.
    loaded: Mutex<bool>,
    /// systemd: the unit is active.
    active: Mutex<bool>,
    /// launchctl bootout succeeds but the job stays loaded.
    stuck: bool,
    /// The next N `launchctl bootstrap` calls fail.
    bootstrap_failures: Mutex<u32>,
    /// systemctl disable reports the unit as unknown.
    missing_unit: bool,
    /// Runs when the supervisor is signalled (`launchctl kill`, `systemctl reload`): stands in
    /// for the supervisor recording its restart.
    on_reload: Option<Box<dyn Fn() + Send + Sync>>,
    /// The next N `launchctl print` calls die of a signal (a Ctrl-C reaching them).
    print_signals: Mutex<u32>,
    /// systemd: the unit file changed since it was loaded (`NeedDaemonReload=yes`).
    need_reload: bool,
    /// launchd: what `launchctl print` adds about the loaded job (arguments, environment, ...).
    job: Option<String>,
}

impl Rec {
    fn launchd_loaded() -> Rec {
        Rec {
            loaded: Mutex::new(true),
            ..Rec::default()
        }
    }

    /// launchd: the job `env`'s plist loads, running.
    fn launchd_running(env: &Env) -> Rec {
        let s = |p: &Path| p.display().to_string();
        Rec {
            job: Some(format!(
                "\targuments = {{\n\t\t{}\n\t\tserve\n\t\t--supervise\n\t}}\n\
                 \tstdout path = {}\n\tstderr path = {}\n\
                 \tenvironment = {{\n\t\tPOOLTIME_HOME => {}\n\t\tXPC_SERVICE_NAME => x\n\t}}\n",
                s(&env.bin),
                s(&env.paths.logs.join("daemon.out")),
                s(&env.paths.logs.join("daemon.err")),
                s(&env.paths.home)
            )),
            ..Rec::launchd_loaded()
        }
    }

    fn systemd_active() -> Rec {
        Rec {
            active: Mutex::new(true),
            ..Rec::default()
        }
    }

    /// The calls so far (and forget them).
    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

fn reply(code: i32, stdout: &str, stderr: &str) -> io::Result<CmdOutput> {
    Ok(CmdOutput {
        success: code == 0,
        code: Some(code),
        stdout: stdout.into(),
        stderr: stderr.into(),
    })
}

impl Runner for Rec {
    fn run(&self, program: &str, args: &[&str]) -> io::Result<CmdOutput> {
        let line = format!("{program} {}", args.join(" "));
        self.calls.lock().unwrap().push(line.clone());
        if self.fail.iter().any(|f| line.starts_with(f)) {
            return reply(1, "", "boom");
        }
        let verb = args.iter().find(|a| !a.starts_with("--")).unwrap_or(&"");
        if (program, *verb) == ("launchctl", "print") {
            let mut left = self.print_signals.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Ok(CmdOutput {
                    success: false,
                    code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
        }
        let mut loaded = self.loaded.lock().unwrap();
        let mut active = self.active.lock().unwrap();
        match (program, *verb) {
            // launchd refuses a label it still has loaded.
            ("launchctl", "bootstrap") if *loaded => {
                reply(5, "", "Bootstrap failed: 5: Input/output error")
            }
            ("launchctl", "bootstrap") => {
                let mut left = self.bootstrap_failures.lock().unwrap();
                if *left > 0 {
                    *left -= 1;
                    return reply(5, "", "Bootstrap failed: 5: Input/output error");
                }
                *loaded = true;
                reply(0, "", "")
            }
            ("launchctl", "bootout") if *loaded => {
                *loaded = self.stuck;
                reply(0, "", "")
            }
            ("launchctl", "bootout") => {
                reply(113, "", "Boot-out failed: 113: Could not find service")
            }
            ("launchctl", "print") if *loaded => reply(
                0,
                &format!(
                    "\tstate = running\n\tpid = 4242\n{}",
                    self.job.as_deref().unwrap_or("")
                ),
                "",
            ),
            ("launchctl", "print") => reply(113, "", "Could not find service"),
            ("systemctl", "enable") => {
                *active = true;
                reply(0, "", "")
            }
            ("systemctl", "disable") if self.missing_unit => reply(
                1,
                "",
                "Failed to disable unit: Unit file pooltime.service does not exist.",
            ),
            ("systemctl", "disable") => {
                *active = false;
                reply(0, "", "")
            }
            ("systemctl", "is-active") if *active => reply(0, "active\n", ""),
            ("systemctl", "is-active") => reply(3, "inactive\n", ""),
            ("systemctl", "status") if *active => reply(0, "Active: active (running)\n", ""),
            ("systemctl", "status") => reply(3, "Active: inactive (dead)\n", ""),
            ("systemctl", "show") if *active => reply(
                0,
                &format!(
                    "MainPID=4242\nNeedDaemonReload={}\n",
                    if self.need_reload { "yes" } else { "no" }
                ),
                "",
            ),
            ("systemctl", "show") => reply(0, "MainPID=0\nNeedDaemonReload=no\n", ""),
            ("launchctl", "kill") | ("systemctl", "reload") => {
                if let Some(f) = &self.on_reload {
                    f();
                }
                reply(0, "", "")
            }
            _ => reply(0, "", ""),
        }
    }
}

fn env_in(root: &Path) -> Env {
    Env {
        paths: Paths::under(&root.join("pt")),
        bin: PathBuf::from("/usr/local/bin/pooltime"),
        home: root.join("home"),
        xdg_config_home: None,
        uid: 501,
        timing: Timing::instant(),
    }
}

const BOOTOUT: &str = "launchctl bootout gui/501/dev.pooltime.daemon";
const PRINT: &str = "launchctl print gui/501/dev.pooltime.daemon";

#[test]
fn launchd_install_writes_plist_bootstraps_and_reinstall_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let rec = Rec::default();
    let plist = dir
        .path()
        .join("home/Library/LaunchAgents/dev.pooltime.daemon.plist");
    assert_eq!(launchd::plist_path(&env), plist);

    launchd::install(&env, &rec).unwrap();
    let body = fs::read_to_string(&plist).unwrap();
    assert_eq!(body, render_launchd_plist(&env.bin, &env.paths));
    assert!(
        env.paths.logs.is_dir(),
        "log dir exists before launchd opens daemon.out"
    );
    let boot = format!("launchctl bootstrap gui/501 {}", plist.display());
    // Not loaded: bootout reports "could not find service", which is fine.
    assert_eq!(rec.calls(), [PRINT, BOOTOUT, &boot]);

    // Re-install: unload the old definition, wait until it is gone, then load the new one.
    launchd::install(&env, &rec).unwrap();
    assert_eq!(rec.calls(), [PRINT, BOOTOUT, PRINT, &boot]);
}

#[test]
fn launchd_install_waits_for_the_unload_and_retries_bootstrap() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());

    // Two transient bootstrap failures, then success.
    let rec = Rec {
        bootstrap_failures: Mutex::new(2),
        ..Rec::default()
    };
    launchd::install(&env, &rec).unwrap();
    let boots = |rec: &Rec| {
        rec.calls()
            .iter()
            .filter(|c| c.starts_with("launchctl bootstrap"))
            .count()
    };
    assert_eq!(boots(&rec), 3);

    // Always failing: gives up after three attempts, with the tool's message.
    let rec = Rec {
        fail: vec!["launchctl bootstrap"],
        ..Rec::default()
    };
    let err = launchd::install(&env, &rec).unwrap_err();
    assert!(format!("{err:#}").contains("boom"), "{err:#}");
    assert_eq!(boots(&rec), 3);

    // A job still draining when the wait ends (timeout, or Ctrl-C twice): loading the new
    // definition is still tried, so the service is not left down; launchd refuses while the
    // old job is there, and the error says what to do.
    let rec = Rec {
        stuck: true,
        ..Rec::launchd_loaded()
    };
    let err = format!("{:#}", launchd::install(&env, &rec).unwrap_err());
    assert!(err.contains("still loaded"), "{err}");
    assert!(err.contains("pooltime service install` again"), "{err}");
    assert_eq!(boots(&rec), 3);

    // Once the old job is gone in time, the new definition loads.
    let rec = Rec {
        stuck: false,
        ..Rec::launchd_loaded()
    };
    launchd::install(&env, &rec).unwrap();
    assert_eq!(boots(&rec), 1);
}

#[test]
fn launchd_install_stops_on_a_real_bootout_failure() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let rec = Rec {
        fail: vec!["launchctl bootout"],
        ..Rec::launchd_loaded()
    };
    // The old job is still loaded: loading the new definition is still tried (launchd refuses
    // while the old one is there), and the error says what to do.
    let err = format!("{:#}", launchd::install(&env, &rec).unwrap_err());
    assert!(err.contains("boom"), "{err}");
    assert!(err.contains("pooltime service install` again"), "{err}");
    assert!(rec.calls().iter().any(|c| c.contains("bootstrap")));

    // uninstall keeps reporting it as an error (and keeps the plist).
    let rec = Rec {
        fail: vec!["launchctl bootout"],
        ..Rec::launchd_loaded()
    };
    assert!(launchd::uninstall(&env, &rec).is_err());
    assert!(launchd::plist_path(&env).exists());
}

#[test]
fn a_print_killed_by_a_signal_is_not_read_as_gone() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = env_in(dir.path());
    // The old job drains: still loaded after bootout. A `print` killed by Ctrl-C answers
    // nothing, which must not end the wait as if the job were gone.
    let rec = Rec {
        stuck: true,
        print_signals: Mutex::new(5),
        ..Rec::launchd_loaded()
    };
    let err = format!("{:#}", launchd::install(&env, &rec).unwrap_err());
    assert!(err.contains("still loaded"), "{err}");
    assert!(err.contains("pooltime service install` again"), "{err}");

    // With time to wait: an unanswered print keeps the wait going until a real answer.
    env.timing.unload_timeout = std::time::Duration::from_secs(5);
    let rec = Rec {
        print_signals: Mutex::new(2),
        ..Rec::launchd_loaded()
    };
    launchd::install(&env, &rec).unwrap();
    let calls = rec.calls();
    let after_bootout: Vec<_> = calls
        .iter()
        .skip_while(|c| !c.starts_with("launchctl bootout"))
        .collect();
    assert_eq!(
        after_bootout
            .iter()
            .filter(|c| c.starts_with("launchctl print"))
            .count(),
        2,
        "kept polling past the unanswered print: {calls:?}"
    );
    assert!(after_bootout
        .last()
        .unwrap()
        .starts_with("launchctl bootstrap"));
}

#[test]
fn launchd_status_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();

    let rec = Rec::launchd_loaded();
    let st = launchd::status(&env, &rec).unwrap();
    assert!(st.installed && st.running, "{st:?}");
    assert!(st.detail.contains("pid = 4242"), "{st:?}");
    assert_eq!(rec.calls(), [PRINT]);

    launchd::restart(&env, &rec).unwrap();
    assert_eq!(
        rec.calls(),
        ["launchctl kickstart -k gui/501/dev.pooltime.daemon"]
    );
}

#[test]
fn launchd_uninstall_status_restart() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let plist = launchd::plist_path(&env);
    launchd::install(&env, &Rec::default()).unwrap();

    // Loaded: bootout, wait until gone, delete.
    let rec = Rec::launchd_loaded();
    assert!(launchd::uninstall(&env, &rec).unwrap());
    assert_eq!(rec.calls(), [PRINT, BOOTOUT, PRINT]);
    assert!(!plist.exists());

    // "Not loaded" (exit 113 / "Could not find service") is benign; removing again is a no-op.
    launchd::install(&env, &Rec::default()).unwrap();
    let rec = Rec::default();
    assert!(launchd::uninstall(&env, &rec).unwrap());
    assert!(!plist.exists());
    assert!(!launchd::uninstall(&env, &rec).unwrap());
}

#[test]
fn launchd_uninstall_failure_keeps_the_definition() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let plist = launchd::plist_path(&env);
    launchd::install(&env, &Rec::default()).unwrap();

    // bootout fails and the job is still loaded: error, plist kept.
    let rec = Rec {
        fail: vec!["launchctl bootout"],
        ..Rec::launchd_loaded()
    };
    let err = launchd::uninstall(&env, &rec).unwrap_err();
    assert!(format!("{err:#}").contains("boom"), "{err:#}");
    assert_eq!(rec.calls(), [PRINT, BOOTOUT, PRINT]);
    assert!(plist.exists(), "a loaded job keeps its definition");

    // bootout succeeds but the job lingers: also an error.
    let rec = Rec {
        stuck: true,
        ..Rec::launchd_loaded()
    };
    assert!(launchd::uninstall(&env, &rec).is_err());
    assert!(plist.exists());

    // bootout fails oddly but the job is gone anyway: fine.
    let rec = Rec {
        fail: vec!["launchctl bootout"],
        ..Rec::default()
    };
    assert!(launchd::uninstall(&env, &rec).unwrap());
    assert!(!plist.exists());
}

#[test]
fn systemd_install_enables_and_reinstall_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let mut env = env_in(dir.path());
    assert_eq!(
        systemd::unit_path(&env),
        dir.path()
            .join("home/.config/systemd/user/pooltime.service")
    );
    env.xdg_config_home = Some(dir.path().join("xdg"));
    let unit = dir.path().join("xdg/systemd/user/pooltime.service");
    assert_eq!(
        systemd::unit_path(&env),
        unit,
        "XDG_CONFIG_HOME is respected"
    );

    let rec = Rec::default();
    systemd::install(&env, &rec).unwrap();
    assert_eq!(
        fs::read_to_string(&unit).unwrap(),
        render_systemd_unit(&env.bin, &env.paths)
    );
    assert_eq!(
        rec.calls(),
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable --now pooltime.service"
        ]
    );

    systemd::install(&env, &rec).unwrap();
    assert_eq!(
        rec.calls(),
        [
            "systemctl --user daemon-reload",
            "systemctl --user enable --now pooltime.service",
            "systemctl --user is-active pooltime.service",
            "systemctl --user restart pooltime.service"
        ],
        "a replaced unit is picked up by the running daemon"
    );

    let st = systemd::status(&env, &rec).unwrap();
    assert!(st.installed && st.running);
    assert_eq!(rec.calls(), ["systemctl --user status pooltime.service"]);

    systemd::restart(&env, &rec).unwrap();
    assert_eq!(rec.calls(), ["systemctl --user restart pooltime.service"]);

    assert!(systemd::uninstall(&env, &rec).unwrap());
    assert!(!unit.exists());
    assert_eq!(
        rec.calls(),
        [
            "systemctl --user is-active pooltime.service",
            "systemctl --user disable --now pooltime.service",
            "systemctl --user daemon-reload"
        ]
    );
}

#[test]
fn systemd_uninstall_failure_policy() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let unit = systemd::unit_path(&env);
    systemd::install(&env, &Rec::default()).unwrap();

    // disable fails and the unit is still active: error, unit file kept.
    let rec = Rec {
        fail: vec!["systemctl --user disable"],
        ..Rec::systemd_active()
    };
    let err = systemd::uninstall(&env, &rec).unwrap_err();
    assert!(format!("{err:#}").contains("boom"), "{err:#}");
    assert!(unit.exists());

    // An unknown unit ("does not exist") is benign.
    let rec = Rec {
        missing_unit: true,
        ..Rec::default()
    };
    assert!(systemd::uninstall(&env, &rec).unwrap());
    assert!(!unit.exists());
    assert!(!systemd::uninstall(&env, &rec).unwrap());

    // A failure for another reason, with the unit not active: nothing left running, so proceed.
    systemd::install(&env, &Rec::default()).unwrap();
    let rec = Rec {
        fail: vec!["systemctl --user disable"],
        ..Rec::default()
    };
    assert!(systemd::uninstall(&env, &rec).unwrap());
    assert!(!unit.exists());
}

#[test]
fn newlines_in_paths_are_rejected() {
    for (bin, home) in [
        ("/usr/local/bin/pool\ntime", "pt"),
        ("/usr/local/bin/pooltime", "p\nt"),
        ("/usr/local/bin/pool\rtime", "pt"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut env = env_in(dir.path());
        env.bin = PathBuf::from(bin);
        env.paths = Paths::under(&dir.path().join(home));
        for backend in [Backend::Launchd, Backend::Systemd] {
            let rec = Rec::default();
            let err = backend.install(&env, &rec).unwrap_err();
            assert!(format!("{err:#}").contains("newline"), "{err:#}");
            assert!(rec.calls().is_empty());
            assert!(!backend.definition_path(&env).exists());
        }
    }
}

#[test]
fn cli_uninstall_reports_an_unload_failure_and_keeps_the_definition() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let plist = launchd::plist_path(&env);
    launchd::install(&env, &Rec::default()).unwrap();
    let rec = Rec {
        fail: vec!["launchctl bootout"],
        ..Rec::launchd_loaded()
    };
    let code = run_with(Backend::Launchd, &env, &rec, ServiceCmd::Uninstall).unwrap();
    assert_eq!(code, 1);
    assert!(plist.exists());
}

// ---- the binary, with a PATH shim -------------------------------------------------------------

fn pooltime(root: &Path, shims: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
    c.env("HOME", root.join("home"))
        .env("POOLTIME_HOME", root.join("pt"))
        .env("XDG_CONFIG_HOME", root.join("home/.config"))
        .env("PATH", shims)
        .env_remove("POOLTIME_PORT")
        .env_remove("POOLTIME_HOST");
    c
}

fn json_of(p: &Path) -> Value {
    serde_json::from_slice(&fs::read(p).unwrap()).unwrap()
}

/// Where the service definition goes under the temp home, plus the load/unload lines the shim logs.
fn platform(home: &Path) -> (PathBuf, &'static str, &'static str) {
    if cfg!(target_os = "macos") {
        (
            home.join("Library/LaunchAgents/dev.pooltime.daemon.plist"),
            "launchctl bootstrap gui/",
            "launchctl bootout gui/",
        )
    } else {
        (
            home.join(".config/systemd/user/pooltime.service"),
            "systemctl --user enable --now pooltime.service",
            "systemctl --user disable --now pooltime.service",
        )
    }
}

/// Connect a profile under the temp home: the user's own settings, the pool env block on top,
/// recorded in the config. Returns the profile and its original settings.
fn connected_profile(home: &Path, paths: &Paths, name: &str) -> (Profile, Value) {
    let dir = home.join(name);
    fs::create_dir_all(&dir).unwrap();
    let r = ProfileRef {
        id: name.trim_start_matches('.').into(),
        settings_dir: dir,
    };
    let p = profile_of(&r);
    let original = json!({"model": "opus", "env": {"KEEP": "1"}});
    fs::write(
        &p.settings_json,
        serde_json::to_vec_pretty(&original).unwrap(),
    )
    .unwrap();
    let block = EnvBlock {
        base_url: "http://127.0.0.1:3460".into(),
        auth_token: "k".into(),
        pins: Pins::default(),
        max_context: None,
    };
    apply(&p, &block, paths).unwrap();
    let mut cfg = Config::load_file(paths).unwrap();
    cfg.profiles.push(r);
    cfg.save(paths).unwrap();
    assert!(is_connected(&p, paths));
    (p, original)
}

fn service(root: &Path, shims: &Path, verb: &str) -> std::process::Output {
    crate::support::procs::output(pooltime(root, shims).args(["service", verb]))
}

#[test]
fn uninstall_disconnects_profiles() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::under(&root.path().join("pt"));
    paths.ensure().unwrap();
    let (shims, log) = service_shims(root.path());
    let (p, original) = connected_profile(&home, &paths, ".claude-svc");
    assert!(json_of(&p.settings_json)["env"]["ANTHROPIC_BASE_URL"].is_string());

    // install -> definition file + shim calls
    let out = service(root.path(), &shims, "install");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (def, load, unload) = platform(&home);
    assert!(
        def.exists(),
        "service definition written under the temp home"
    );
    let calls = fs::read_to_string(&log).unwrap();
    assert!(calls.contains(load), "{calls}");

    // uninstall -> profile restored, service unloaded and removed
    let out = service(root.path(), &shims, "uninstall");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !is_connected(&p, &paths),
        "profile no longer points at the pool"
    );
    assert_eq!(json_of(&p.settings_json), original, "settings restored");
    assert!(Config::load_file(&paths).unwrap().profiles.is_empty());
    assert!(!def.exists());
    let calls = fs::read_to_string(&log).unwrap();
    assert!(calls.contains(unload), "{calls}");
    assert!(calls.rfind(unload).unwrap() > calls.find(load).unwrap());

    // A second uninstall is a harmless no-op.
    assert!(service(root.path(), &shims, "uninstall").status.success());
}

#[test]
fn uninstall_with_an_unrestorable_profile_exits_1_but_removes_the_service() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::under(&root.path().join("pt"));
    paths.ensure().unwrap();
    let (shims, log) = service_shims(root.path());
    let (good, original) = connected_profile(&home, &paths, ".claude-good");
    let (bad, _) = connected_profile(&home, &paths, ".claude-bad");
    assert!(service(root.path(), &shims, "install").status.success());

    // `env` is no longer an object: that profile cannot be restored.
    fs::write(&bad.settings_json, r#"{"env": 5}"#).unwrap();

    let out = service(root.path(), &shims, "uninstall");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not restored"), "{stderr}");
    assert!(
        !stderr.contains("\"k\""),
        "no credentials in the output: {stderr}"
    );
    let (def, _, unload) = platform(&home);
    assert!(!def.exists(), "the service is removed regardless");
    assert!(fs::read_to_string(&log).unwrap().contains(unload));
    assert_eq!(json_of(&good.settings_json), original, "others restored");
    let left = Config::load_file(&paths).unwrap().profiles;
    assert_eq!(left.len(), 1, "the failed profile stays recorded: {left:?}");
    assert_eq!(left[0].id, "claude-bad");
}

#[test]
fn uninstall_aborts_on_a_corrupt_config_without_touching_the_service() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let paths = Paths::under(&root.path().join("pt"));
    paths.ensure().unwrap();
    let (shims, log) = service_shims(root.path());
    assert!(service(root.path(), &shims, "install").status.success());
    let (def, _, _) = platform(&home);
    let def_before = fs::read(&def).unwrap();
    let calls_before = fs::read_to_string(&log).unwrap();

    fs::write(&paths.config, "this is = not [valid toml").unwrap();
    let out = service(root.path(), &shims, "uninstall");
    assert!(!out.status.success());
    assert_eq!(fs::read(&def).unwrap(), def_before, "definition untouched");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        calls_before,
        "no launchctl/systemctl calls after the abort"
    );
}

// ---- seamless restart -------------------------------------------------------------------------

fn write_supervisor(paths: &Paths, st: &SupervisorState) {
    fs::create_dir_all(&paths.run).unwrap();
    fs::write(
        paths.run.join("supervisor.json"),
        serde_json::to_vec(st).unwrap(),
    )
    .unwrap();
}

fn live_supervisor(restarts: u64) -> SupervisorState {
    SupervisorState {
        // This test process: alive, so the file counts as a running supervisor.
        pid: std::process::id(),
        version: "1.0.0".into(),
        generation: restarts + 1,
        worker_pid: Some(4243),
        worker_version: Some("1.1.0".into()),
        draining: vec![],
        restarts,
        restarting: false,
        last_restart: None,
        ..SupervisorState::default()
    }
}

/// A recorder whose "supervisor" answers a restart signal with `result`.
fn rec_answering(paths: &Paths, result: RestartResult) -> Rec {
    let paths = paths.clone();
    Rec {
        on_reload: Some(Box::new(move || {
            let mut st = live_supervisor(1);
            st.draining = vec![4242];
            st.last_restart = Some(result.clone());
            write_supervisor(&paths, &st);
        })),
        ..Rec::launchd_loaded()
    }
}

#[test]
fn restart_signals_the_supervisor_and_reports_the_handover() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    write_supervisor(&env.paths, &live_supervisor(0));
    let ok = RestartResult {
        ok: true,
        generation: 2,
        error: None,
    };
    let rec = rec_answering(&env.paths, ok);
    match restart(Backend::Launchd, &env, &rec).unwrap() {
        Restarted::HandedOver { state: st, joined } => {
            assert!(!joined);
            assert_eq!(st.generation, 2);
            assert_eq!(st.draining, [4242]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        rec.calls(),
        ["launchctl kill SIGHUP gui/501/dev.pooltime.daemon"],
        "no kickstart: the port never closes"
    );

    // systemd: the same through `systemctl reload` (ExecReload sends SIGHUP).
    let sd = tempfile::tempdir().unwrap();
    let env = env_in(sd.path());
    systemd::install(&env, &Rec::default()).unwrap();
    write_supervisor(&env.paths, &live_supervisor(0));
    let rec = rec_answering(
        &env.paths,
        RestartResult {
            ok: true,
            generation: 2,
            error: None,
        },
    );
    assert!(matches!(
        restart(Backend::Systemd, &env, &rec).unwrap(),
        Restarted::HandedOver { joined: false, .. }
    ));
    assert_eq!(rec.calls(), ["systemctl --user reload pooltime.service"]);
}

/// A unit from 1.1.x reloads with `/bin/kill` (absent on NixOS): the next reload rewrites just
/// that line to go through pooltime itself, `daemon-reload`s, then reloads.
#[test]
fn systemd_reload_upgrades_a_bin_kill_exec_reload() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    systemd::install(&env, &Rec::default()).unwrap();
    let path = systemd::unit_path(&env);
    let current = std::fs::read_to_string(&path).unwrap();
    let reload_line = current
        .lines()
        .find(|l| l.starts_with("ExecReload="))
        .unwrap()
        .to_string();
    let start = current
        .lines()
        .find_map(|l| l.strip_prefix("ExecStart="))
        .unwrap();
    assert_eq!(
        reload_line,
        format!(
            "ExecReload={} service signal-reload $MAINPID",
            start.strip_suffix(" serve --supervise").unwrap()
        )
    );
    assert!(!current.contains("/bin/kill"));
    assert_eq!(
        systemd::upgrade_exec_reload(&current),
        ExecReloadUpgrade::Keep,
        "already current"
    );

    let old = current.replace(&reload_line, "ExecReload=/bin/kill -HUP $MAINPID");
    std::fs::write(&path, &old).unwrap();
    let rec = Rec::default();
    systemd::reload(&env, &rec).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), current);
    assert_eq!(
        rec.calls(),
        [
            "systemctl --user daemon-reload",
            "systemctl --user reload pooltime.service"
        ]
    );
    // A unit without the supervisor is left to `service restart`'s reinstall.
    assert_eq!(
        systemd::upgrade_exec_reload("ExecStart=/x/pooltime serve\nExecReload=/bin/kill\n"),
        ExecReloadUpgrade::Keep
    );
    // Hand-edited ExecReload= lines are never touched.
    let custom = current.replace(
        &reload_line,
        "ExecReload=/run/current-system/sw/bin/kill -HUP $MAINPID",
    );
    assert_eq!(
        systemd::upgrade_exec_reload(&custom),
        ExecReloadUpgrade::Custom
    );
    let two = current.replace(
        &reload_line,
        "ExecReload=/bin/kill -HUP $MAINPID\nExecReload=/usr/bin/true",
    );
    assert_eq!(
        systemd::upgrade_exec_reload(&two),
        ExecReloadUpgrade::Custom
    );
    std::fs::write(&path, &two).unwrap();
    let rec = Rec::default();
    systemd::reload(&env, &rec).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), two, "left alone");
    assert_eq!(rec.calls(), ["systemctl --user reload pooltime.service"]);
}

/// Updating the unit is best effort: a unit that cannot be rewritten (a read-only unit dir, a
/// symlink into a config manager's store) is left as it is and the reload still happens.
#[test]
fn systemd_reload_goes_ahead_when_the_unit_cannot_be_updated() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    systemd::install(&env, &Rec::default()).unwrap();
    let path = systemd::unit_path(&env);
    let current = std::fs::read_to_string(&path).unwrap();
    let reload_line = current
        .lines()
        .find(|l| l.starts_with("ExecReload="))
        .unwrap()
        .to_string();
    let old = current.replace(&reload_line, "ExecReload=/bin/kill -HUP $MAINPID");

    // Read-only unit dir: the atomic write fails.
    std::fs::write(&path, &old).unwrap();
    let unit_dir = path.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let rec = Rec::default();
    let res = systemd::reload(&env, &rec);
    std::fs::set_permissions(&unit_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    res.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), old, "unchanged");
    assert_eq!(rec.calls(), ["systemctl --user reload pooltime.service"]);

    // A symlinked unit: the link stays a link and its target is not rewritten.
    let target = dir.path().join("managed-pooltime.service");
    std::fs::write(&target, &old).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let rec = Rec::default();
    systemd::reload(&env, &rec).unwrap();
    assert!(std::fs::symlink_metadata(&path)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), old);
    assert_eq!(rec.calls(), ["systemctl --user reload pooltime.service"]);
}

/// `ExecReload`'s target: `pooltime service signal-reload <pid>` sends that process `SIGHUP`.
#[test]
fn signal_reload_sends_sighup() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = crate::support::procs::spawn(Command::new("sleep").arg("30"));
    let out = crate::support::procs::output(Command::new(env!("CARGO_BIN_EXE_pooltime")).args([
        "service",
        "signal-reload",
        &child.id().to_string(),
    ]));
    assert!(out.status.success(), "{out:?}");
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGHUP));
    assert!(pooltime::service::signal_reload(0).is_err());
    assert!(pooltime::service::signal_reload(1).is_err());
}

#[test]
fn a_restart_already_in_progress_is_reported_as_such() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    let mut busy = live_supervisor(0);
    busy.restarting = true;
    write_supervisor(&env.paths, &busy);
    let ok = RestartResult {
        ok: true,
        generation: 2,
        error: None,
    };
    let rec = rec_answering(&env.paths, ok);
    assert!(matches!(
        restart(Backend::Launchd, &env, &rec).unwrap(),
        Restarted::HandedOver { joined: true, .. }
    ));

    write_supervisor(&env.paths, &busy);
    let failed = RestartResult {
        ok: false,
        generation: 1,
        error: Some("boom".into()),
    };
    let rec = rec_answering(&env.paths, failed);
    let err = format!("{:#}", restart(Backend::Launchd, &env, &rec).unwrap_err());
    assert!(err.contains("already in progress"), "{err}");
}

#[test]
fn a_failed_handover_is_an_error_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    write_supervisor(&env.paths, &live_supervisor(0));
    let rec = rec_answering(
        &env.paths,
        RestartResult {
            ok: false,
            generation: 1,
            error: Some("the new worker exited before it was ready (exit status: 1)".into()),
        },
    );
    let err = restart(Backend::Launchd, &env, &rec).unwrap_err();
    let msg = format!("{err:#}");
    assert!(msg.contains("exited before it was ready"), "{msg}");
    assert!(msg.contains("keeps serving"), "{msg}");

    // No verdict at all (Timing::instant gives it no time): an error, not a silent success.
    write_supervisor(&env.paths, &live_supervisor(0));
    let rec = Rec::launchd_loaded();
    let err = restart(Backend::Launchd, &env, &rec).unwrap_err();
    assert!(format!("{err:#}").contains("did not confirm"), "{err:#}");
}

#[test]
fn restart_without_a_running_supervisor_restarts_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    // A file left by a supervisor that was killed does not count.
    let mut dead = live_supervisor(3);
    dead.pid = i32::MAX as u32;
    write_supervisor(&env.paths, &dead);
    let rec = Rec::launchd_loaded();
    assert_eq!(
        restart(Backend::Launchd, &env, &rec).unwrap(),
        Restarted::Started
    );
    assert_eq!(
        rec.calls(),
        ["launchctl kickstart -k gui/501/dev.pooltime.daemon"]
    );
}

#[test]
fn restart_reinstalls_a_definition_from_before_seamless_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let plist = launchd::plist_path(&env);
    fs::create_dir_all(plist.parent().unwrap()).unwrap();
    let old = render_launchd_plist(&env.bin, &env.paths)
        .replace("    <string>--supervise</string>\n", "");
    fs::write(&plist, &old).unwrap();
    assert_eq!(Backend::Launchd.supervised(&env), Some(false));

    let rec = Rec::launchd_loaded();
    assert_eq!(
        restart(Backend::Launchd, &env, &rec).unwrap(),
        Restarted::Reinstalled
    );
    assert_eq!(Backend::Launchd.supervised(&env), Some(true));
    let calls = rec.calls();
    assert!(
        calls.iter().any(|c| c.starts_with("launchctl bootstrap")),
        "{calls:?}"
    );

    // Nothing installed: says so.
    let none = tempfile::tempdir().unwrap();
    let err = restart(Backend::Launchd, &env_in(none.path()), &Rec::default()).unwrap_err();
    assert!(format!("{err:#}").contains("service install"), "{err:#}");
}

#[test]
fn status_shows_the_supervisor_and_an_outdated_definition() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let plist = launchd::plist_path(&env);
    launchd::install(&env, &Rec::default()).unwrap();
    let mut st = live_supervisor(1);
    st.draining = vec![4242];
    let line = pooltime::cli::service::supervisor_line(&st);
    assert!(line.contains("generation 2: pid 4243 (v1.1.0)"), "{line}");
    assert!(line.contains("1 older generation(s) draining"), "{line}");

    let old = fs::read_to_string(&plist)
        .unwrap()
        .replace("    <string>--supervise</string>\n", "");
    fs::write(&plist, old).unwrap();
    assert_eq!(Backend::Launchd.supervised(&env), Some(false));
    assert!(pooltime::cli::service::OLD_DEFINITION.contains("pooltime service install"));
}

// ---- service install over a running service ---------------------------------------------------

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The supervisor the recorder's service runs (`pid = 4242`), on `version`, its worker on
/// `worker`, from the binary `env_in` names, listening on the default address.
fn running_supervisor(version: &str, worker: &str) -> SupervisorState {
    SupervisorState {
        pid: 4242,
        version: version.into(),
        generation: 1,
        worker_pid: Some(4243),
        worker_version: Some(worker.into()),
        can_upgrade: true,
        binary: Some("/usr/local/bin/pooltime".into()),
        listen: Some("127.0.0.1:3460".into()),
        ..SupervisorState::default()
    }
}

/// A scripted supervisor for the in-place upgrade, and a scripted terminal.
#[derive(Default)]
struct FakeLive {
    sup: Option<SupervisorState>,
    after: Option<SupervisorState>,
    tty: bool,
    answer: bool,
    calls: Mutex<Vec<String>>,
}

impl FakeLive {
    fn calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl Live for FakeLive {
    fn supervisor(&self) -> Option<SupervisorState> {
        self.sup.clone()
    }
    fn is_supervisor(&self, pid: u32) -> bool {
        self.sup.as_ref().is_some_and(|s| s.pid == pid)
    }
    fn signal_upgrade(&self, pid: u32) -> anyhow::Result<()> {
        self.calls.lock().unwrap().push(format!("usr2 {pid}"));
        Ok(())
    }
    fn wait_upgrade(&self, after: u64) -> Option<SupervisorState> {
        self.calls.lock().unwrap().push(format!("wait {after}"));
        self.after.clone()
    }
}

impl Ask for FakeLive {
    fn tty(&self) -> bool {
        self.tty
    }
    fn confirm(&self, q: &str) -> anyhow::Result<bool> {
        self.calls.lock().unwrap().push(format!("ask {q}"));
        Ok(self.answer)
    }
}

fn install_with(
    backend: Backend,
    env: &Env,
    rec: &Rec,
    live: &FakeLive,
    args: InstallArgs,
) -> (i32, String) {
    let mut out = Vec::new();
    let code = install(backend, env, rec, live, live, &args, &mut out).unwrap();
    (code, String::from_utf8(out).unwrap())
}

fn upgraded_to(from: &str) -> SupervisorState {
    SupervisorState {
        upgrades: 1,
        last_upgrade: Some(UpgradeResult {
            ok: true,
            from_version: from.into(),
            version: VERSION.into(),
            error: None,
        }),
        generation: 2,
        ..running_supervisor(VERSION, VERSION)
    }
}

/// No `bootout`/`bootstrap`/`restart`/`disable`: the service was never stopped.
fn assert_never_stopped(calls: &[String]) {
    for c in calls {
        for verb in [
            "bootout",
            "bootstrap",
            "kickstart",
            " restart ",
            " disable ",
            " stop ",
        ] {
            assert!(!c.contains(verb), "{c} in {calls:?}");
        }
    }
}

#[test]
fn install_over_an_unchanged_definition_upgrades_the_supervisor_in_place() {
    for backend in [Backend::Launchd, Backend::Systemd] {
        let dir = tempfile::tempdir().unwrap();
        let env = env_in(dir.path());
        backend.install(&env, &Rec::default()).unwrap();
        let def = fs::read_to_string(backend.definition_path(&env)).unwrap();
        let rec = Rec {
            active: Mutex::new(true),
            ..Rec::launchd_running(&env)
        };
        let live = FakeLive {
            sup: Some(running_supervisor("0.9.0", "0.9.0")),
            after: Some(upgraded_to("0.9.0")),
            ..FakeLive::default()
        };
        let (code, out) = install_with(backend, &env, &rec, &live, InstallArgs::default());
        assert_eq!(code, 0, "{backend:?}: {out}");
        assert_eq!(live.calls(), ["usr2 4242", "wait 0"], "{backend:?}");
        assert_never_stopped(&rec.calls());
        assert!(out.contains("definition is unchanged"), "{out}");
        assert!(
            out.contains(&format!(
                "supervisor 0.9.0 -> {VERSION}, worker 0.9.0 -> {VERSION} (pid 4242 kept"
            )),
            "{out}"
        );
        assert_eq!(
            fs::read_to_string(backend.definition_path(&env)).unwrap(),
            def
        );
    }
}

#[test]
fn install_hands_over_to_a_new_worker_when_only_the_worker_is_behind() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    let paths = env.paths.clone();
    let rec = Rec {
        on_reload: Some(Box::new(move || {
            let mut st = running_supervisor(VERSION, VERSION);
            st.generation = 2;
            st.restarts = 1;
            st.draining = vec![4243];
            st.last_restart = Some(RestartResult {
                ok: true,
                generation: 2,
                error: None,
            });
            write_supervisor(&paths, &st);
        })),
        ..Rec::launchd_running(&env)
    };
    let live = FakeLive {
        sup: Some(running_supervisor(VERSION, "0.9.0")),
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 0, "{out}");
    assert!(live.calls().is_empty(), "no SIGUSR2");
    let calls = rec.calls();
    assert!(
        calls.contains(&"launchctl kill SIGHUP gui/501/dev.pooltime.daemon".to_string()),
        "{calls:?}"
    );
    assert_never_stopped(&calls);
    assert!(
        out.contains("restarted without closing the port: generation 2"),
        "{out}"
    );
}

#[test]
fn install_with_everything_current_still_reloads_onto_the_installed_binary() {
    // A rebuilt or reinstalled binary keeps its version: replace the supervisor in place anyway.
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    systemd::install(&env, &Rec::default()).unwrap();
    let rec = Rec::systemd_active();
    let live = FakeLive {
        sup: Some(running_supervisor(VERSION, VERSION)),
        after: Some(upgraded_to(VERSION)),
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Systemd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 0, "{out}");
    assert_eq!(live.calls(), ["usr2 4242", "wait 0"]);
    assert_eq!(
        rec.calls(),
        [
            "systemctl --user status pooltime.service",
            "systemctl --user show -p MainPID -p NeedDaemonReload pooltime.service",
            "systemctl --user enable pooltime.service"
        ]
    );
    assert!(out.contains("already runs pooltime"), "{out}");
    assert!(out.contains("reloaded onto the installed binary"), "{out}");
}

#[test]
fn an_upgraded_supervisor_on_another_address_is_reported() {
    // A 1.3.0 supervisor records no address; the pre-check (a connection to the configured
    // one) cannot tell 0.0.0.0 from 127.0.0.1. The upgraded supervisor reports the socket.
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    let rec = Rec::launchd_running(&env);
    let mut before = running_supervisor("0.9.0", "0.9.0");
    before.listen = Some("127.0.0.1:3460".into());
    for (listen, says) in [
        (
            Some("0.0.0.0:3460"),
            "still listens on 0.0.0.0:3460 but config.toml says 127.0.0.1:3460",
        ),
        (None, "did not report the address"),
    ] {
        let mut after = upgraded_to("0.9.0");
        after.listen = listen.map(str::to_string);
        let live = FakeLive {
            sup: Some(before.clone()),
            after: Some(after),
            ..FakeLive::default()
        };
        let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
        assert_eq!(code, 1, "{out}");
        assert!(out.contains(says), "{out}");
        assert!(out.contains("service install --restart"), "{out}");
        assert_never_stopped(&rec.calls());
    }
}

#[test]
fn a_failed_in_place_upgrade_exits_1_and_never_falls_back_to_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    let mut after = running_supervisor("0.9.0", "0.9.0");
    after.upgrades = 1;
    after.last_upgrade = Some(UpgradeResult {
        ok: false,
        from_version: "0.9.0".into(),
        version: "0.9.0".into(),
        error: Some("config.toml could not be loaded".into()),
    });
    let rec = Rec::launchd_running(&env);
    let live = FakeLive {
        sup: Some(running_supervisor("0.9.0", "0.9.0")),
        after: Some(after),
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 1, "{out}");
    assert_never_stopped(&rec.calls());
    assert!(
        out.contains("upgrade failed: config.toml could not be loaded"),
        "{out}"
    );
    assert!(out.contains("--restart"), "{out}");

    // Upgraded, but onto some other version (another binary at that path): exit 1, named.
    let mut other = upgraded_to("0.9.0");
    other.version = "9.9.9".into();
    other.last_upgrade.as_mut().unwrap().version = "9.9.9".into();
    let live = FakeLive {
        sup: Some(running_supervisor("0.9.0", "0.9.0")),
        after: Some(other),
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("now runs 9.9.9"), "{out}");
}

#[test]
fn a_changed_definition_is_a_full_restart_that_asks_first() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let plist = launchd::plist_path(&env);
    launchd::install(&env, &Rec::default()).unwrap();
    let old = fs::read_to_string(&plist)
        .unwrap()
        .replace("<integer>10</integer>", "<integer>5</integer>");
    fs::write(&plist, &old).unwrap();
    let sup = || Some(running_supervisor(VERSION, VERSION));

    // No terminal, no --yes: nothing happens.
    let rec = Rec::launchd_loaded();
    let live = FakeLive {
        sup: sup(),
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("the service definition changed"), "{out}");
    assert!(out.contains("new requests get"), "{out}");
    assert!(out.contains("pass --yes"), "{out}");
    assert_never_stopped(&rec.calls());
    assert_eq!(fs::read_to_string(&plist).unwrap(), old);

    // A terminal and a "no".
    let live = FakeLive {
        sup: sup(),
        tty: true,
        ..FakeLive::default()
    };
    let (code, _) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 1);
    assert_eq!(live.calls(), ["ask Restart the pooltime service now?"]);
    assert_never_stopped(&rec.calls());

    // A "yes": the old way (unload, wait, load).
    let live = FakeLive {
        sup: sup(),
        tty: true,
        answer: true,
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 0, "{out}");
    assert!(rec.calls().contains(&BOOTOUT.to_string()));
    assert_ne!(fs::read_to_string(&plist).unwrap(), old);

    // --yes without a terminal, and --restart with an unchanged definition: no question.
    let live = FakeLive {
        sup: sup(),
        ..FakeLive::default()
    };
    let args = InstallArgs {
        restart: true,
        yes: true,
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, args);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("--restart was given"), "{out}");
    assert!(live.calls().is_empty());
    assert!(rec.calls().contains(&BOOTOUT.to_string()));
}

#[test]
fn an_old_supervisor_or_a_stale_unit_is_a_full_restart() {
    // A supervisor from before in-place upgrades.
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    let mut old = running_supervisor("1.2.0", "1.2.0");
    old.can_upgrade = false;
    old.binary = None;
    old.listen = None;
    let rec = Rec::launchd_running(&env);
    let live = FakeLive {
        sup: Some(old),
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("(1.2.0) predates in-place upgrades"), "{out}");

    // systemd holds an older copy of the unit than the file.
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    systemd::install(&env, &Rec::default()).unwrap();
    let rec = Rec {
        need_reload: true,
        ..Rec::systemd_active()
    };
    let live = FakeLive {
        sup: Some(running_supervisor(VERSION, VERSION)),
        ..FakeLive::default()
    };
    let args = InstallArgs {
        yes: true,
        ..InstallArgs::default()
    };
    let (code, out) = install_with(Backend::Systemd, &env, &rec, &live, args);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("loaded service differs"), "{out}");
    assert!(rec
        .calls()
        .contains(&"systemctl --user restart pooltime.service".to_string()));

    // A port changed in config.toml: the supervisor keeps the socket it bound.
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    fs::write(&env.paths.config, "port = 3999\n").unwrap();
    let live = FakeLive {
        sup: Some(running_supervisor(VERSION, VERSION)),
        ..FakeLive::default()
    };
    let (code, out) = install_with(
        Backend::Launchd,
        &env,
        &Rec::launchd_running(&env),
        &live,
        InstallArgs::default(),
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("host or port in config.toml differs"), "{out}");

    // launchd still runs a job loaded from another plist (edited, not reloaded).
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    launchd::install(&env, &Rec::default()).unwrap();
    let mut rec = Rec::launchd_running(&env);
    rec.job = rec.job.map(|j| {
        j.replace(
            "\t\t--supervise\n",
            "\t\t--supervise\n\t\t--i-stopped-bro\n",
        )
    });
    let live = FakeLive {
        sup: Some(running_supervisor(VERSION, VERSION)),
        ..FakeLive::default()
    };
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("loaded service differs"), "{out}");
}

#[test]
fn install_with_nothing_running_never_asks() {
    let dir = tempfile::tempdir().unwrap();
    let env = env_in(dir.path());
    let rec = Rec::default();
    let live = FakeLive::default();
    let (code, out) = install_with(Backend::Launchd, &env, &rec, &live, InstallArgs::default());
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("installed and started"), "{out}");
    assert!(live.calls().is_empty());
    assert!(launchd::plist_path(&env).exists());
}

/// `pooltime agent service install --headless` with no terminal on stdin (`curl … | sh`) and a
/// `sudo` that would succeed without a password: sudo is never called unless `--yes` approves
/// it, and then only as `sudo -n`. Every command it may run is a stub in a temp PATH.
#[test]
fn a_headless_agent_service_never_runs_sudo_without_a_terminal_unless_approved() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let pt_home = home.join(".pooltime");
    let stubs = dir.path().join("stubs");
    let log = dir.path().join("calls");
    fs::create_dir_all(pt_home.join("fleet")).unwrap();
    fs::create_dir_all(&stubs).unwrap();
    fs::write(
        pt_home.join("fleet/agent.toml"),
        "server = \"https://fleet.example.lan:3470\"\ntoken = \"ptf_0000\"\nmachine = \"mini-1\"\ncert = \"cert.pem\"\n",
    )
    .unwrap();
    let stub = |name: &str, body: &str| {
        let p = stubs.join(name);
        fs::write(
            &p,
            format!(
                "#!/bin/sh\nprintf '{name} %s\\n' \"$*\" >> '{}'\n{body}\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    };
    stub("sudo", "exit 0");
    stub("id", "echo me");
    stub("loginctl", "exit 1");
    stub("systemctl", "exit 0");
    stub("launchctl", "exit 0");
    let run = |extra: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.args(["agent", "service", "install", "--headless"])
            .args(extra)
            .env_clear()
            .env("HOME", &home)
            .env("POOLTIME_HOME", &pt_home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("PATH", &stubs)
            .stdin(std::process::Stdio::null());
        crate::support::procs::output(&mut c)
    };
    let out = run(&[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("no terminal"), "{err}");
    let calls = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !calls.contains("sudo"),
        "sudo ran without a terminal:\n{calls}"
    );

    let out = run(&["--yes"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = fs::read_to_string(&log).unwrap_or_default();
    let sudo: Vec<&str> = calls.lines().filter(|l| l.starts_with("sudo ")).collect();
    assert!(!sudo.is_empty(), "{calls}");
    assert!(sudo.iter().all(|l| l.starts_with("sudo -n ")), "{calls}");
}
