//! `pooltime view join` and `pooltime view --json` against the in-process fleet server.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use pooltime::fleet::proto::{
    Command as FleetCommand, CommandResult, QueuedCommand, Snapshot, PROTOCOL_VERSION,
    VERSION_HEADER,
};
use pooltime::fleet::server::auth::{CodeTrust, Role};
use pooltime::fleet::server::Settings;
use pooltime::fleet::view::client::Client;

use super::fleet_server::{machine, start};
use crate::support::procs;

fn view(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    procs::output(
        Command::new(env!("CARGO_BIN_EXE_pooltime"))
            .env("POOLTIME_HOME", home)
            .arg("view")
            .args(args)
            .stdin(std::process::Stdio::null()),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn join_then_json_prints_the_snapshot() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    f.report(&m, &machine("mini", &["app"], 2)).await;
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::View,
            "laptop",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();

    let out = view(home.path(), &["join", &code]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let fleet = home.path().join("fleet");
    for file in ["view.toml", "view-server.pem"] {
        let mode = std::fs::metadata(fleet.join(file))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{file}");
    }

    let out = view(home.path(), &["--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let snap: Snapshot = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(snap.machines.len(), 1);
    assert_eq!(snap.machines[0].name, "mini");
    assert_eq!(snap.sessions.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_machine_code_is_not_a_view_code_and_json_needs_a_join() {
    let f = start(Settings::default()).await;
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::Machine,
            "mini",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    let out = view(home.path(), &["join", &code]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a view"));
    let out = view(home.path(), &["--json"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("pooltime view join"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_client_pins_through_the_server_to_the_machine() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = machine("mini", &["app"], 1);
    report.capabilities.push("pin".into());
    f.report(&m, &report).await;
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::View,
            "laptop",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    let cfg = pooltime::fleet::view::join(home.path(), &code)
        .await
        .unwrap();
    let client = Client::new(&cfg).unwrap();
    let pin = tokio::spawn(async move { client.pin("mini-s0", true).await });

    let http =
        pooltime::fleet::tls::pinned_client(&std::fs::read_to_string(&cfg.cert).unwrap()).unwrap();
    let get = |path: String| {
        http.request(reqwest::Method::GET, format!("{}{path}", f.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&m)
    };
    let cmds: Vec<QueuedCommand> = get("/fleet/v1/commands?wait=10".into())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        cmds[0].command,
        FleetCommand::Pin {
            session_id: "mini-s0".into(),
            pinned: true
        }
    );
    http.post(format!(
        "{}/fleet/v1/commands/{}/result",
        f.base, cmds[0].id
    ))
    .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
    .bearer_auth(&m)
    .json(&CommandResult {
        ok: true,
        ..Default::default()
    })
    .send()
    .await
    .unwrap();
    let (machine_name, result) = pin.await.unwrap().unwrap();
    assert_eq!(machine_name, "mini");
    assert!(result.ok);
}

/// Join a view into `f` with the CLI; returns its `POOLTIME_HOME`.
fn joined_view(f: &super::fleet_server::Fleet) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::View,
            "laptop",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    let out = view(home.path(), &["join", &code]);
    assert!(out.status.success(), "{out:?}");
    home
}

/// Act as machine `token`: take the next queued command and answer it with `result`.
async fn answer_next(
    f: &super::fleet_server::Fleet,
    token: &str,
    result: CommandResult,
) -> FleetCommand {
    let cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=10", Some(token), None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/commands/{}/result", cmds[0].id),
            Some(token),
            Some(serde_json::to_value(&result).unwrap()),
        )
        .await;
    assert!(r.status().is_success(), "{r:?}");
    cmds[0].command.clone()
}

/// Run `pooltime view ARGS` off the async runtime.
fn view_bg(home: &std::path::Path, args: &[&str]) -> tokio::task::JoinHandle<std::process::Output> {
    let home = home.to_path_buf();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    tokio::task::spawn_blocking(move || {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        view(&home, &args)
    })
}

fn stdout_json(out: &std::process::Output) -> serde_json::Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_reply_peek_and_stop_from_the_command_line() {
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = machine("mini", &["app"], 1);
    report
        .capabilities
        .extend(["reply".to_owned(), "peek".to_owned()]);
    f.report(&m, &report).await;
    let home = joined_view(&f);

    // start: the dispatch the view would send, and the new session's id back.
    let run = view_bg(
        home.path(),
        &[
            "start",
            "app",
            "fix the flaky login test",
            "--machine",
            "mini",
            "--json",
        ],
    );
    let cmd = answer_next(
        &f,
        &m,
        CommandResult {
            ok: true,
            session_id: Some("mini-new".into()),
            job_id: Some("j1".into()),
            ..Default::default()
        },
    )
    .await;
    match cmd {
        FleetCommand::Dispatch {
            repo, prompt, name, ..
        } => {
            assert_eq!(repo, "app");
            assert_eq!(prompt, "fix the flaky login test");
            assert!(!name.is_empty());
        }
        other => panic!("{other:?}"),
    }
    let v = stdout_json(&run.await.unwrap());
    assert_eq!(v["ok"], true);
    assert_eq!(v["machine"], "mini");
    assert_eq!(v["session_id"], "mini-new");

    // reply, by a unique start of a listed id.
    let run = view_bg(home.path(), &["reply", "mini-s", "yes, go ahead"]);
    let cmd = answer_next(
        &f,
        &m,
        CommandResult {
            ok: true,
            ..Default::default()
        },
    )
    .await;
    match cmd {
        FleetCommand::Reply {
            session_id, text, ..
        } => {
            assert_eq!(session_id, "mini-s0");
            assert_eq!(text, "yes, go ahead");
        }
        other => panic!("{other:?}"),
    }
    let out = run.await.unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "sent to mini-s0 on mini"
    );

    // peek: the session's latest text.
    let run = view_bg(home.path(), &["peek", "mini-s0", "--json"]);
    let cmd = answer_next(
        &f,
        &m,
        CommandResult {
            ok: true,
            peek: Some(pooltime_plugin::Peek {
                session_id: "mini-s0".into(),
                last_text: Some("All tests pass.".into()),
                transcript: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(cmd, FleetCommand::Peek { .. }), "{cmd:?}");
    let v = stdout_json(&run.await.unwrap());
    assert_eq!(v["peek"]["last_text"], "All tests pass.");
    assert_eq!(v["machine"], "mini");

    // stop, refused by the machine: exit 1 with its reason.
    let run = view_bg(home.path(), &["stop", "mini-s0"]);
    let cmd = answer_next(
        &f,
        &m,
        CommandResult {
            ok: false,
            error: Some("no such session".into()),
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(cmd, FleetCommand::Stop { .. }), "{cmd:?}");
    let out = run.await.unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("no such session"));

    // A refused peek still answers in JSON.
    let run = view_bg(home.path(), &["peek", "mini-s0", "--json"]);
    answer_next(
        &f,
        &m,
        CommandResult {
            ok: false,
            error: Some("no transcript".into()),
            ..Default::default()
        },
    )
    .await;
    let out = run.await.unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], false);
    assert!(v["error"].as_str().unwrap().contains("no transcript"));

    // A profile the machine's agent can't take is refused before anything is sent.
    let out = view(
        home.path(),
        &[
            "start",
            "app",
            "go",
            "--machine",
            "mini",
            "--profile",
            "work",
        ],
    );
    assert!(!out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("too old to take a profile"));
}

/// The view's link server ([`pooltime::fleet::view::links`]) against the in-process fleet server
/// and a fake remote machine: a click on a remote session's file gets the machine's file through
/// the fleet (the agent decides what may be read), a text file with a line as numbered lines,
/// `~/…` as the machine's home, a name found elsewhere as a redirect that keeps the line; a
/// request naming another host or another token never reaches the machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_link_server_opens_a_remote_sessions_files_through_the_fleet() {
    use base64::Engine as _;
    use pooltime::fleet::view::links;

    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let mut report = machine("mini", &["app"], 1);
    report.capabilities.push("files".into());
    f.report(&m, &report).await;
    let home = tempfile::tempdir().unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::View,
            "laptop",
            pooltime::fleet::server::auth::JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    let cfg = pooltime::fleet::view::join(home.path(), &code)
        .await
        .unwrap();
    let served = links::serve(Client::new(&cfg).unwrap()).await.unwrap();
    let rest = served.strip_prefix("http://127.0.0.1:").unwrap();
    let (port, token) = rest.split_once('/').unwrap();
    assert_eq!(token.len(), 32, "a 128-bit token");
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let ok = |data: &[u8], path: Option<&str>| CommandResult {
        ok: true,
        data: Some(base64::engine::general_purpose::STANDARD.encode(data)),
        path: path.map(str::to_owned),
        ..Default::default()
    };
    // What a click asks for, the path the machine is asked to read, and what it answers.
    let open = |url: String| {
        let http = http.clone();
        tokio::spawn(async move { http.get(url).send().await.unwrap() })
    };

    let target = links::Target::remote(&served, "mini", "s-1", "/Users/me/app");
    let shown = links::Rewrite::new(target).apply(b"see docs/notes.md:2 and profile-compare.html");
    let shown = String::from_utf8(shown).unwrap();
    let urls: Vec<&str> = shown
        .split("\x1b]8;;")
        .filter_map(|s| s.split_once("\x1b\\").map(|(u, _)| u))
        .filter(|u| !u.is_empty())
        .collect();
    assert_eq!(
        urls,
        [
            format!("{served}/mini/s-1/Users/me/app/docs/notes.md?line=2#L2"),
            format!("{served}/mini/s-1/Users/me/app/profile-compare.html"),
        ]
    );

    // A text file at a line: numbered lines, that one marked.
    let req = open(urls[0].replace("#L2", ""));
    let cmd = answer_next(&f, &m, ok(b"one\ntwo <b>\nthree\n", None)).await;
    assert_eq!(
        cmd,
        FleetCommand::ReadFile {
            path: "/Users/me/app/docs/notes.md".into(),
            session_id: Some("s-1".into()),
        }
    );
    let r = req.await.unwrap();
    assert_eq!(r.status(), 200);
    let h = r.headers().clone();
    assert_eq!(h["content-type"], "text/html; charset=utf-8");
    assert_eq!(h["content-security-policy"], "sandbox");
    assert_eq!(h["referrer-policy"], "no-referrer");
    let page = r.text().await.unwrap();
    assert!(
        page.contains("<tr id=L2 class=at><td>2</td><td>two &lt;b&gt;</td></tr>"),
        "{page}"
    );

    // An HTML page as itself, sandboxed.
    let req = open(urls[1].to_owned());
    answer_next(&f, &m, ok(b"<h1>Profile compare</h1>", None)).await;
    let r = req.await.unwrap();
    assert_eq!(r.headers()["content-type"], "text/html; charset=utf-8");
    assert_eq!(r.headers()["content-security-policy"], "sandbox");
    assert_eq!(r.text().await.unwrap(), "<h1>Profile compare</h1>");

    // `~/…` is the machine's home; no session asks without one.
    let req = open(format!("{served}/mini/-/~/notes/x.md"));
    let cmd = answer_next(&f, &m, ok(b"x", None)).await;
    assert_eq!(
        cmd,
        FleetCommand::ReadFile {
            path: "~/notes/x.md".into(),
            session_id: None,
        }
    );
    assert_eq!(req.await.unwrap().text().await.unwrap(), "x");

    // Found elsewhere: shown from there, still at its line.
    let req = open(format!("{served}/mini/s-1/Users/me/app/notes.md?line=7"));
    answer_next(&f, &m, ok(b"x", Some("/Users/me/out dir/notes.md"))).await;
    let r = req.await.unwrap();
    assert_eq!(r.status(), 307);
    assert_eq!(
        r.headers()["location"],
        format!("/{token}/mini/s-1/Users/me/out%20dir/notes.md?line=7").as_str()
    );

    // A file the machine refuses says why.
    let req = open(format!("{served}/mini/s-1/Users/me/.ssh/id_ed25519.pub"));
    answer_next(
        &f,
        &m,
        CommandResult::err("refused: sensitive file /Users/me/.ssh/id_ed25519.pub"),
    )
    .await;
    let r = req.await.unwrap();
    assert_eq!(r.status(), 404);
    assert!(r.text().await.unwrap().contains("refused: sensitive file"));

    // Another host name (a page rebound to 127.0.0.1) or token: answered here, never asked of
    // the machine.
    let r = http
        .get(format!("{served}/mini/s-1/Users/me/app/a.md"))
        .header("host", format!("attacker.example:{port}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = http
        .get(format!(
            "http://127.0.0.1:{port}/{}/mini/s-1/Users/me/app/a.md",
            "0".repeat(32)
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let queued: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=1", Some(&m), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(queued.is_empty(), "{queued:?}");
}
