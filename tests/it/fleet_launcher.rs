//! The launcher as launchd or systemd runs it (`pooltime agent launch`), with temporary homes.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pooltime::fleet::launcher::slots::{self, Now};

use crate::fleet_agent::{join_and_configure, Fake, Server};
use crate::support::procs;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn launch(home: &Path, fake: Option<&Fake>) -> Child {
    let mut c = Command::new(env!("CARGO_BIN_EXE_pooltime"));
    c.args(["agent", "launch"])
        .env("HOME", home)
        .env("POOLTIME_HOME", home)
        .env("CLAUDE_CONFIG_DIR", home.join("claude"))
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(home.join("launcher.log")).unwrap());
    if let Some(f) = fake {
        c.env("FAKE_DIR", f.dir.path());
    }
    procs::spawn(&mut c)
}

fn until(what: &str, home: &Path, f: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !f() {
        let log = || std::fs::read_to_string(home.join("launcher.log")).unwrap_or_default();
        assert!(Instant::now() < end, "never {what}:\n{}", log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn signal(c: &Child, sig: libc::c_int) {
    // SAFETY: plain kill(2) on a child that hasn't been waited for.
    unsafe {
        libc::kill(c.id() as libc::pid_t, sig);
    }
}

#[test]
fn its_agent_ends_with_it() {
    let home = tempfile::tempdir().unwrap();
    let (h, fleet) = (home.path(), home.path().join("fleet"));
    let bin = slots::slot_bin(&fleet, "1.0.0");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let log = h.join("log");
    let body = format!(
        "#!/bin/bash\nfd=$4\ntrap 'echo stopped >>\"{0}\"; exit 0' TERM\necho started >>\"{0}\"\n\
         while read -r -u $fd l; do echo \"$l\" >>\"{0}\"; done\necho alone >>\"{0}\"\n",
        log.display()
    );
    std::fs::write(&bin, body).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let said = |what: &str| {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains(what)
    };
    // Killed: the agent notices, so that the service manager starts one clean set.
    let mut c = launch(h, None);
    until("active", h, || said("active"));
    signal(&c, libc::SIGKILL);
    c.wait().unwrap();
    until("alone", h, || said("alone"));
    // Stopped: it leaves once its agent has.
    std::fs::remove_file(&log).unwrap();
    let mut c = launch(h, None);
    until("active", h, || said("active"));
    signal(&c, libc::SIGTERM);
    assert!(c.wait().unwrap().success());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_real_agent_is_heard_through_it() {
    let server = Server::new();
    let home = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let (h, fleet) = (home.path(), home.path().join("fleet"));
    join_and_configure(&server, "mini", &fake, &fleet, repo.path()).await;
    std::fs::create_dir_all(h.join("claude")).unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_pooltime"));
    slots::set_up(&fleet, VERSION, bin, bin, false).unwrap();
    let mut c = launch(h, Some(&fake));
    tokio::task::block_in_place(|| {
        until("heard", h, || Now::load(&fleet).is_some_and(|n| n.heard));
        let worker = Now::load(&fleet).unwrap().worker.unwrap();
        assert_ne!(worker, c.id());
        // It dies: another one is there at once.
        // SAFETY: plain kill(2) on the agent this test's launcher started.
        unsafe {
            libc::kill(worker as libc::pid_t, libc::SIGKILL);
        }
        until("heard again", h, || {
            Now::load(&fleet).is_some_and(|n| n.heard && n.worker != Some(worker))
        });
        signal(&c, libc::SIGTERM);
        assert!(c.wait().unwrap().success());
    });
}
