//! `pooltime view take-over` as it is built, against the in-process fleet server: a made-up shop's
//! try-out list comes over after a typed yes and not before, a second run changes nothing, and it goes
//! back.

use std::path::{Path, PathBuf};
use std::process::Command;

use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use serde_json::Value;

use super::fleet_server::{start_in, Fleet};
use super::view_ends::View;

/// A copy of the shop's files with their times moved to now, since a list lets go of what is old.
pub(crate) fn shop(to: &Path) -> PathBuf {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/try-out-shop");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let by = now.unwrap().as_secs() - 1_798_090_000;
    let to = to.join("shop");
    std::fs::create_dir_all(to.join("checks")).unwrap();
    for name in std::fs::read_dir(&from)
        .unwrap()
        .chain(std::fs::read_dir(from.join("checks")).unwrap())
    {
        let path = name.unwrap().path();
        if path.is_file() {
            let text = std::fs::read_to_string(&path).unwrap();
            // Every time in them is `179800` and four digits more.
            let mut parts = text.split("179800");
            let mut out = parts.next().unwrap().to_owned();
            for p in parts {
                let at = 1_798_000_000 + p[..4].parse::<u64>().unwrap() + by;
                out += &format!("{at}{}", &p[4..]);
            }
            std::fs::write(to.join(path.strip_prefix(&from).unwrap()), out).unwrap();
        }
    }
    to
}

/// All files under `dir` with what is in them.
pub(crate) fn all_of(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        match path.is_dir() {
            true => out.extend(all_of(&path)),
            false => out.push((path.clone(), std::fs::read(&path).unwrap())),
        }
    }
    out.sort();
    out
}

async fn lists(f: &Fleet, token: &str) -> Vec<Value> {
    let got = f.req("GET", "/fleet/v1/lists", Some(token), None).await;
    let v: Value = got.json().await.unwrap();
    v["lists"].as_array().unwrap().clone()
}

/// The command on a terminal, with `more` after the folder.
pub(crate) fn on_a_terminal(base: &str, home: tempfile::TempDir, dir: &Path, more: &str) -> View {
    let mut cmd = Command::new("/bin/sh");
    // The rig adds `view`, which the shell takes as an argument of its own.
    cmd.args(["-c", r#"exec "$BIN" view take-over "$DIR" $MORE"#, "sh"])
        .env("BIN", env!("CARGO_BIN_EXE_pooltime"))
        .env("DIR", dir)
        .env("MORE", more)
        .env("NO_PROXY", "127.0.0.1")
        .env_remove("CLAUDECODE");
    View::start_by(cmd, home, base)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_try_outs_list_comes_over_after_a_yes_and_goes_back() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        ..Settings::default()
    })
    .await;
    let v = f.join(Role::View, "owner").await;
    let home = || async {
        let home = tempfile::tempdir().unwrap();
        let code = f.join_code(Role::View, "desk");
        let joined = pooltime::fleet::view::client::join(&home.path().join("fleet"), &code).await;
        joined.unwrap();
        home
    };
    let d = tempfile::tempdir().unwrap();
    let dir = shop(d.path());
    let was = all_of(&dir);

    // Without a terminal nobody can say yes.
    let desk = home().await;
    for (more, ok) in [(vec!["--dry-run"], true), (vec![], false)] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pooltime"));
        cmd.args(["view", "take-over"]).arg(&dir).args(&more);
        cmd.env("POOLTIME_HOME", desk.path())
            .env("HOME", desk.path());
        cmd.env("NO_PROXY", "127.0.0.1").env_remove("CLAUDECODE");
        cmd.stdin(std::process::Stdio::null());
        let out = tokio::task::spawn_blocking(move || cmd.output()).await;
        let out = out.unwrap().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.success(), ok, "{out:?}");
        assert!(said.contains("6 requests: 5 open, 1 closed"), "{said}");
        assert!(said.contains("Left out"), "{said}");
        assert!(lists(&f, &v).await.is_empty());
    }

    let mut run = on_a_terminal(&f.base, desk, &dir, "");
    run.shows("Type yes:").await;
    run.keys(b"y\r");
    run.shows("Nothing was changed.").await;
    assert!(!run.ends().await);
    assert!(lists(&f, &v).await.is_empty());

    let mut run = on_a_terminal(&f.base, home().await, &dir, "");
    run.shows("Type yes:").await;
    run.keys(b"yes\r");
    run.shows("Done: list").await;
    run.shows("`pooltime assistant --profile claude-try`").await;
    assert!(run.ends().await);
    let all = lists(&f, &v).await;
    assert_eq!(all.len(), 1);
    assert_eq!(
        (&all[0]["project"], &all[0]["about"]["running"]),
        (&"acme/shop".into(), &"setting_up".into())
    );

    let mut run = on_a_terminal(&f.base, home().await, &dir, "");
    run.shows("All of it is there already").await;
    assert!(run.ends().await);
    assert_eq!(lists(&f, &v).await, all);

    let mut run = on_a_terminal(&f.base, home().await, &dir, "--back");
    run.shows("Type yes:").await;
    run.keys(b"yes\r");
    run.shows("Deleted.").await;
    assert!(run.ends().await);
    assert!(lists(&f, &v).await.is_empty());
    assert_eq!(all_of(&dir), was, "its files are as they were");
}
