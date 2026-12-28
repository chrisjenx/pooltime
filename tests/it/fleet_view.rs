//! `pooltime view join` and `pooltime view --json` against the in-process fleet server.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use pooltime::fleet::proto::{
    Command as FleetCommand, CommandResult, QueuedCommand, Snapshot, PROTOCOL_VERSION,
    VERSION_HEADER,
};
use pooltime::fleet::server::auth::{CodeTrust, Role};
use pooltime::fleet::server::Settings;
use pooltime::fleet::view::client::{Client, ViewConfig};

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

/// The view follows the lists of this server, which come compressed, and of an older one, which
/// knows nothing of that and sends them plain. Where something on the way spoils the compressed
/// ones, it asks for plain ones.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_client_follows_compressed_lists_and_an_older_servers_plain_ones() {
    use axum::body::Body;
    use axum::extract::{Path, RawQuery};
    use futures_util::StreamExt;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    let f = start(Settings::default()).await;
    let m = f.join(Role::Machine, "mini").await;
    let home = joined_view(&f);
    let cfg = ViewConfig::load(&home.path().join("fleet")).unwrap();

    // Passes the stream on: as asked (`new`), as an older server would send it (`old`), or as a
    // bad proxy does, without its encoding (`mute`), with another one (`gzip`) or with a broken
    // body (`broken`). `split` is an older server too, with a piece in its first list that starts
    // like zstd; `cut` ends its first stream after a list, as a restart does. Notes what the server
    // sent: its encoding, by which kind.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let http =
        pooltime::fleet::tls::pinned_client(&std::fs::read_to_string(&cfg.cert).unwrap()).unwrap();
    let pass = {
        let (seen, base, token) = (seen.clone(), f.base.clone(), cfg.token.clone());
        async move |Path(kind): Path<String>, RawQuery(q): RawQuery| {
            let q = q.filter(|_| !["old", "split"].contains(&kind.as_str()));
            let q = q.unwrap_or_default();
            let got = http
                .get(format!("{base}/fleet/v1/events?{q}"))
                .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
                .bearer_auth(token)
                .send()
                .await
                .unwrap();
            let encoding = got.headers().get("content-encoding").cloned();
            let again = {
                let mut seen = seen.lock().unwrap();
                let again = seen.iter().any(|(k, _)| *k == kind);
                seen.push((kind.clone(), encoding.clone()));
                again
            };
            let spoil = kind == "broken" && encoding.is_some();
            let body = got.bytes_stream().map(move |b| match spoil {
                true => b.map(|_| "not zstd".into()),
                false => b,
            });
            let before = futures_util::stream::iter([": ", "(a comment)\n\n"])
                .take(if kind == "split" { 2 } else { 0 })
                .then(async |piece| {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Ok(piece.into())
                });
            let most = if kind == "cut" && !again {
                1
            } else {
                usize::MAX
            };
            let body = Body::from_stream(before.chain(body.take(most)));
            let mut resp = axum::response::Response::new(body);
            let encoding = encoding.map(|e| match kind.as_str() {
                "gzip" => "gzip".parse().unwrap(),
                _ => e,
            });
            if let Some(e) = encoding.filter(|_| kind != "mute") {
                resp.headers_mut().insert("content-encoding", e);
            }
            resp
        }
    };
    let app = axum::Router::new().route("/{kind}/fleet/v1/events", axum::routing::get(pass));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    for kind in ["new", "old", "split", "cut", "mute", "gzip", "broken"] {
        let client = Client::new(&ViewConfig {
            server: format!("http://{at}/{kind}"),
            ..cfg.clone()
        })
        .unwrap();
        let (tx, mut lists) = tokio::sync::mpsc::unbounded_channel();
        let follower = tokio::spawn(async move { client.follow(|s| drop(tx.send(s))).await });
        for n in 1..4 {
            f.report(&m, &machine("mini", &["app"], n)).await;
            let listed = async {
                // `None`: the stream is down, and comes back.
                while (lists.recv().await.unwrap()).is_none_or(|s| s.sessions.len() != n) {}
            };
            let listed = tokio::time::timeout(Duration::from_secs(10), listed).await;
            listed.unwrap_or_else(|_| panic!("{kind}: no list with {n} sessions"));
        }
        follower.abort();
    }
    server.abort();
    let seen = seen.lock().unwrap();
    let kinds: Vec<_> = seen
        .iter()
        .map(|(k, e)| (k.as_str(), e.as_ref().map(|e| e.as_bytes())))
        .collect();
    let zstd = Some(&b"zstd"[..]);
    let mut expected = vec![("new", zstd), ("old", None), ("split", None)];
    // A stream that just ended is asked for compressed again.
    expected.extend([("cut", zstd), ("cut", zstd)]);
    for kind in ["mute", "gzip", "broken"] {
        // Once compressed, then plain.
        expected.extend([(kind, zstd), (kind, None)]);
    }
    assert_eq!(kinds, expected);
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
/// and a fake remote machine: each session is its own origin (port and token); a click on a remote
/// session's file gets the machine's file through the fleet (the agent decides what may be read),
/// an HTML page unsandboxed with its relative files beside it, a text file with a line as numbered
/// lines, `~/…` as the machine's home, a name found elsewhere as a redirect that keeps the line; a
/// request naming another host, a service worker, another token, or another session's files
/// never reaches the machine; listeners of sessions gone from the snapshot close.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_link_server_opens_a_remote_sessions_files_through_the_fleet() {
    use base64::Engine as _;
    use pooltime::fleet::view::{links, relink};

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
    let links = links::serve(Client::new(&cfg).unwrap()).unwrap();
    // `http://127.0.0.1:<port>/<token>/<machine>/<session>`, made once per session.
    let parts = |base: &str| -> (String, String) {
        let rest = base.strip_prefix("http://127.0.0.1:").unwrap();
        let (port, rest) = rest.split_once('/').unwrap();
        (port.to_owned(), rest.split('/').next().unwrap().to_owned())
    };
    let served = links.base("mini", "s-1").unwrap();
    assert_eq!(links.base("mini", "s-1").unwrap(), served, "kept");
    let (port, token) = parts(&served);
    assert_eq!(token.len(), 32, "a 128-bit token");
    assert!(served.ends_with("/mini/s-1"), "{served}");
    let other = links.base("mini", "s-2").unwrap();
    let elsewhere = links.base("mini-2", "s-1").unwrap();
    let no_session = links.base("mini", "").unwrap();
    for b in [&other, &elsewhere, &no_session] {
        let (p, t) = parts(b);
        assert_ne!(p, port, "its own origin: {b}");
        assert_ne!(t, token, "its own token: {b}");
    }
    assert!(no_session.ends_with("/mini/-"), "{no_session}");
    for b in [&served, &other, &elsewhere, &no_session] {
        let p: u16 = parts(b).0.parse().unwrap();
        assert!((20000..=60000).contains(&p), "a random port: {b}");
    }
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

    let target = links.target("mini", "s-1", "/Users/me/app").unwrap();
    let (rows, cols) = (24.try_into().unwrap(), 80.try_into().unwrap());
    let shown = relink::Relink::new(target, rows, cols)
        .apply(b"see docs/notes.md:2 and profile-compare.html");
    let shown = String::from_utf8(shown).unwrap();
    let urls: Vec<&str> = shown
        .split("\x1b]8;")
        .filter_map(|s| s.split_once("\x1b\\")?.0.split_once(';'))
        .map(|(_, u)| u)
        .filter(|u| !u.is_empty())
        .collect();
    assert_eq!(
        urls,
        [
            format!("{served}/Users/me/app/docs/notes.md?line=2#L2"),
            format!("{served}/Users/me/app/profile-compare.html"),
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
            offset: None,
            len: None,
        }
    );
    let r = req.await.unwrap();
    assert_eq!(r.status(), 200);
    let h = r.headers().clone();
    assert_eq!(h["content-type"], "text/html; charset=utf-8");
    assert_eq!(
        h["content-security-policy"], "default-src 'none'; style-src 'unsafe-inline'; sandbox",
        "pooltime's own page runs nothing"
    );
    assert_eq!(h["referrer-policy"], "same-origin");
    let page = r.text().await.unwrap();
    assert!(
        page.contains("<tr id=L2 class=at><td>2</td><td>two &lt;b&gt;</td></tr>"),
        "{page}"
    );

    // An HTML page as itself, not sandboxed: its session's port is its own origin.
    let req = open(urls[1].to_owned());
    answer_next(&f, &m, ok(b"<h1>Profile compare</h1>", None)).await;
    let r = req.await.unwrap();
    let h = r.headers().clone();
    assert_eq!(h["content-type"], "text/html; charset=utf-8");
    assert!(h.get("content-security-policy").is_none(), "{h:?}");
    assert_eq!(h["cross-origin-resource-policy"], "same-origin");
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert_eq!(r.text().await.unwrap(), "<h1>Profile compare</h1>");

    // Its script, by a relative URL: the file beside it, for the same session.
    let page = reqwest::Url::parse(urls[1]).unwrap();
    let req = open(page.join("app.js").unwrap().to_string());
    let cmd = answer_next(&f, &m, ok(b"document.title = 'x'", None)).await;
    assert_eq!(
        cmd,
        FleetCommand::ReadFile {
            path: "/Users/me/app/app.js".into(),
            session_id: Some("s-1".into()),
            offset: None,
            len: None,
        }
    );
    let r = req.await.unwrap();
    assert_eq!(
        r.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    assert!(r.headers().get("content-security-policy").is_none());
    assert!(r.headers().get("clear-site-data").is_none(), "not a page");

    // The first page opened on a port clears the storage an earlier listener on it left (never
    // the cookies, shared by every port); later ones keep what this session's pages stored.
    let page_open = |url: String| {
        let http = http.clone();
        tokio::spawn(async move {
            http.get(url)
                .header("sec-fetch-dest", "document")
                .send()
                .await
                .unwrap()
        })
    };
    for first in [true, false] {
        let req = page_open(urls[1].to_owned());
        answer_next(&f, &m, ok(b"<p>x</p>", None)).await;
        let r = req.await.unwrap();
        assert_eq!(r.status(), 200);
        let cleared = r.headers().get("clear-site-data");
        if first {
            assert_eq!(cleared.unwrap(), "\"storage\"");
        } else {
            assert!(cleared.is_none());
        }
    }

    // `~/…` is the machine's home; no session asks without one.
    let req = open(format!("{no_session}/~/notes/x.md"));
    let cmd = answer_next(&f, &m, ok(b"x", None)).await;
    assert_eq!(
        cmd,
        FleetCommand::ReadFile {
            path: "~/notes/x.md".into(),
            session_id: None,
            offset: None,
            len: None,
        }
    );
    assert_eq!(req.await.unwrap().text().await.unwrap(), "x");

    // Found elsewhere: shown from there, still at its line.
    let req = open(format!("{served}/Users/me/app/notes.md?line=7"));
    answer_next(&f, &m, ok(b"x", Some("/Users/me/out dir/notes.md"))).await;
    let r = req.await.unwrap();
    assert_eq!(r.status(), 307);
    assert_eq!(
        r.headers()["location"],
        format!("/{token}/mini/s-1/Users/me/out%20dir/notes.md?line=7").as_str()
    );

    // A file the machine refuses says why.
    let req = open(format!("{served}/Users/me/.ssh/id_ed25519.pub"));
    answer_next(
        &f,
        &m,
        CommandResult::err("refused: sensitive file /Users/me/.ssh/id_ed25519.pub"),
    )
    .await;
    let r = req.await.unwrap();
    assert_eq!(r.status(), 404);
    assert!(r.text().await.unwrap().contains("refused: sensitive file"));

    // Another host name (a page rebound to 127.0.0.1, even `localhost`, which other local
    // services share), a service worker (it would outlive the listener), another token, or
    // another session's or machine's files on this session's port (even with that session's own
    // token): answered here, never asked of the machine.
    for host in [
        format!("attacker.example:{port}"),
        format!("localhost:{port}"),
    ] {
        let r = http
            .get(format!("{served}/Users/me/app/a.md"))
            .header("host", &host)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "{host}");
    }
    let r = http
        .get(format!("{served}/Users/me/app/sw.js"))
        .header("service-worker", "script")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "no service worker");
    let (_, other_token) = parts(&other);
    for url in [
        format!(
            "http://127.0.0.1:{port}/{}/mini/s-1/Users/me/app/a.md",
            "0".repeat(32)
        ),
        format!("http://127.0.0.1:{port}/{token}/mini/s-2/Users/me/app/a.md"),
        format!("http://127.0.0.1:{port}/{token}/mini-2/s-1/Users/me/app/a.md"),
        format!("http://127.0.0.1:{port}/{token}/mini/-/Users/me/app/a.md"),
        format!("http://127.0.0.1:{port}/{other_token}/mini/s-2/Users/me/app/a.md"),
    ] {
        let r = http.get(&url).send().await.unwrap();
        assert_eq!(r.status(), 404, "{url}");
    }
    let queued: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=1", Some(&m), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(queued.is_empty(), "{queued:?}");

    // A machine and session that need percent-encoding: the link encodes them, the listener
    // matches them decoded and asks the fleet for that machine (which has no such machine).
    let odd = links.base("mini 1", "s/1").unwrap();
    assert!(odd.ends_with("/mini%201/s%2F1"), "{odd}");
    let r = http
        .get(format!("{odd}/Users/me/a.md"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let text = r.text().await.unwrap();
    assert!(text.starts_with("/Users/me/a.md on mini 1: "), "{text}");

    // Sessions gone from the snapshot for the grace period close their listeners; the ones
    // still listed keep theirs.
    links.keep(
        [("mini", "s-1")],
        ["mini"],
        std::time::Instant::now() + links::GRACE,
    );
    let fresh = reqwest::Client::new();
    for gone in [&other, &elsewhere, &odd] {
        let url = format!("{gone}/Users/me/a.md");
        let mut closed = false;
        for _ in 0..100 {
            if fresh.get(&url).send().await.is_err() {
                closed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(closed, "{gone} still listening");
    }
    for kept in [&served, &no_session] {
        let r = fresh
            .get(format!("{kept}/Users/me/sw.js"))
            .header("service-worker", "script")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "{kept} still listening");
    }
    assert_eq!(links.base("mini", "s-1").unwrap(), served);
    assert_ne!(links.base("mini", "s-2").unwrap(), other, "a new origin");
}

/// Audio and video through the view's link server: a `Range` is asked of the machine as that part
/// (206, `Content-Range`), the whole file comes a part at a time, an older agent's whole file is
/// cut to the range, and a range past the end is a 416. A page's absolute URL goes on under the
/// token, only for this port's own pages. Everything opened from the terminal shows in the
/// browser, animated GIFs included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_link_server_plays_media_in_parts_and_shows_it_in_the_browser() {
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
    let links = links::serve(Client::new(&cfg).unwrap()).unwrap();
    let base = links.base("mini", "s-1").unwrap();
    let rest = base.strip_prefix("http://127.0.0.1:").unwrap();
    let (port, rest) = rest.split_once('/').unwrap();
    let token = rest.split('/').next().unwrap().to_owned();
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let part = |data: &[u8], size: Option<u64>| CommandResult {
        ok: true,
        data: Some(base64::engine::general_purpose::STANDARD.encode(data)),
        size,
        ..Default::default()
    };
    let read = |path: &str, offset: Option<u64>, len: Option<u64>| FleetCommand::ReadFile {
        path: path.into(),
        session_id: Some("s-1".into()),
        offset,
        len,
    };
    // A request with these headers, and its status, headers and body.
    let get = |url: String, headers: Vec<(&'static str, String)>| {
        let http = http.clone();
        tokio::spawn(async move {
            let mut req = http.get(url);
            for (k, v) in headers {
                req = req.header(k, v);
            }
            let r = req.send().await.unwrap();
            let (status, h) = (r.status().as_u16(), r.headers().clone());
            (status, h, r.bytes().await.unwrap().to_vec())
        })
    };
    let range = |v: &str| vec![("range", v.to_owned())];
    const PART: u64 = 4 << 20;
    let video = "/Users/me/app/demo.mp4";

    // The first two bytes, as Safari asks before it plays.
    let req = get(format!("{base}{video}"), range("bytes=0-1"));
    let cmd = answer_next(&f, &m, part(b"01", Some(10))).await;
    assert_eq!(cmd, read(video, Some(0), Some(2)));
    let (status, h, body) = req.await.unwrap();
    assert_eq!(status, 206);
    assert_eq!(h["content-range"], "bytes 0-1/10");
    assert_eq!(h["content-length"], "2");
    assert_eq!(h["accept-ranges"], "bytes");
    assert_eq!(h["content-type"], "video/mp4");
    assert_eq!(body, b"01");

    // The rest from a byte on, across two parts: each asked for as the browser reads.
    let size = PART + 3;
    let req = get(format!("{base}{video}"), range("bytes=0-"));
    let first: Vec<u8> = (0..PART).map(|i| (i % 251) as u8).collect();
    assert_eq!(
        answer_next(&f, &m, part(&first, Some(size))).await,
        read(video, Some(0), Some(PART))
    );
    assert_eq!(
        answer_next(&f, &m, part(b"xyz", Some(size))).await,
        read(video, Some(PART), Some(3))
    );
    let (status, h, body) = req.await.unwrap();
    assert_eq!(status, 206);
    assert_eq!(
        h["content-range"],
        format!("bytes 0-{}/{size}", size - 1).as_str()
    );
    assert_eq!(body.len() as u64, size);
    assert_eq!(&body[..PART as usize], &first[..]);
    assert_eq!(&body[PART as usize..], b"xyz");

    // No range on audio: the whole file, still in parts (one here).
    let req = get(format!("{base}/Users/me/app/a.mp3"), vec![]);
    answer_next(&f, &m, part(b"ID3 tag", Some(7))).await;
    let (status, h, body) = req.await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(h["content-type"], "audio/mpeg");
    assert!(h.get("content-range").is_none());
    assert_eq!(body, b"ID3 tag");

    // The last bytes: the size first, then that part.
    let req = get(format!("{base}{video}"), range("bytes=-4"));
    assert_eq!(
        answer_next(&f, &m, part(b"", Some(10))).await,
        read(video, Some(0), Some(0))
    );
    assert_eq!(
        answer_next(&f, &m, part(b"6789", Some(10))).await,
        read(video, Some(6), Some(4))
    );
    let (status, h, body) = req.await.unwrap();
    assert_eq!((status, &body[..]), (206, &b"6789"[..]));
    assert_eq!(h["content-range"], "bytes 6-9/10");

    // An older agent sends the whole file: the range is cut from it.
    let req = get(format!("{base}{video}"), range("bytes=2-4"));
    answer_next(&f, &m, part(b"0123456789", None)).await;
    let (status, h, body) = req.await.unwrap();
    assert_eq!((status, &body[..]), (206, &b"234"[..]));
    assert_eq!(h["content-range"], "bytes 2-4/10");

    // A last byte past any size is the end of the file.
    let req = get(
        format!("{base}{video}"),
        range("bytes=8-18446744073709551615"),
    );
    assert_eq!(
        answer_next(&f, &m, part(b"89", Some(10))).await,
        read(video, Some(8), Some(PART))
    );
    let (status, h, body) = req.await.unwrap();
    assert_eq!((status, &body[..]), (206, &b"89"[..]));
    assert_eq!(h["content-range"], "bytes 8-9/10");

    // Past the end.
    let req = get(format!("{base}{video}"), range("bytes=10-"));
    answer_next(&f, &m, part(b"", Some(10))).await;
    let (status, h, _) = req.await.unwrap();
    assert_eq!(status, 416);
    assert_eq!(h["content-range"], "bytes */10");

    // Any file answers a range (a PDF viewer asks for parts too).
    let req = get(format!("{base}/Users/me/app/doc.pdf"), range("bytes=1-2"));
    answer_next(&f, &m, part(b"%PDF", Some(4))).await;
    let (status, h, body) = req.await.unwrap();
    assert_eq!((status, &body[..]), (206, &b"%P"[..]));
    assert_eq!(h["content-type"], "application/pdf");

    // A page's absolute URL, which the browser resolves against the port alone, goes on under
    // the token when this port's own page asks; anything else never reaches the machine.
    let page = format!("{base}/Users/me/app/mock.html");
    let abs = format!("http://127.0.0.1:{port}/Users/me/app/img/x%20y.png?v=2");
    let req = get(abs.clone(), vec![("referer", page.clone())]);
    let (status, h, _) = req.await.unwrap();
    assert_eq!(status, 307);
    assert_eq!(
        h["location"],
        format!("/{token}/mini/s-1/Users/me/app/img/x%20y.png?v=2").as_str()
    );
    let other = links.base("mini", "s-2").unwrap();
    for (url, headers) in [
        (abs.clone(), vec![]),
        (
            abs.clone(),
            vec![("referer", format!("{other}/Users/me/app/mock.html"))],
        ),
        (
            abs.clone(),
            vec![(
                "referer",
                format!("http://127.0.0.1:{port}/Users/me/app/a.html"),
            )],
        ),
        (
            format!("http://127.0.0.1:{port}/favicon.ico"),
            vec![("referer", page.clone())],
        ),
    ] {
        let (status, _, _) = get(url.clone(), headers.clone()).await.unwrap();
        assert_eq!(status, 404, "{url} {headers:?}");
    }
    let (status, _, _) = get(
        abs.clone(),
        vec![("referer", page.clone()), ("host", "localhost:1".into())],
    )
    .await
    .unwrap();
    assert_eq!(status, 403);

    // Opened from the terminal (a click, no page before it): the file itself, never a download
    // opened in another app.
    for (name, ct) in [
        ("spin.gif", "image/gif"),
        ("shot.PNG", "image/png"),
        ("photo.heic", "image/heic"),
        ("take.mp3", "audio/mpeg"),
        ("clip.mov", "video/quicktime"),
        ("run.command", "text/plain; charset=utf-8"),
    ] {
        let req = get(
            format!("{base}/Users/me/app/{name}"),
            vec![
                ("sec-fetch-dest", "document".to_owned()),
                ("sec-fetch-mode", "navigate".to_owned()),
                ("sec-fetch-site", "none".to_owned()),
            ],
        );
        // Media is asked for in parts, which may be bigger than a file sent whole.
        let parts = (name != "run.command").then_some((0, PART));
        assert_eq!(
            answer_next(&f, &m, part(b"data", parts.map(|_| 4))).await,
            read(
                &format!("/Users/me/app/{name}"),
                parts.map(|p| p.0),
                parts.map(|p| p.1)
            ),
            "{name}"
        );
        let (status, h, body) = req.await.unwrap();
        assert_eq!((status, &body[..]), (200, &b"data"[..]), "{name}");
        assert_eq!(h["content-type"], ct, "{name}");
        assert!(h.get("content-disposition").is_none(), "{name}");
    }
    let queued: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=1", Some(&m), None)
        .await
        .json()
        .await
        .unwrap();
    assert!(queued.is_empty(), "{queued:?}");
}

/// What `v` opens on a decision whose session runs on another machine: each file is asked for on
/// that machine first, by the rules it reads files with; what is there opens on one page with each
/// under its name, one thing alone as itself, and what isn't says why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_decision_shows_opens_from_another_machine() {
    use base64::Engine as _;
    use pooltime::fleet::agent::files;
    use pooltime::fleet::view::assistant::looks::{self, LookAt, LookOpen};
    use pooltime::fleet::view::links;
    use std::sync::{Arc, Mutex};

    let f = Arc::new(start(Settings::default()).await);
    let m = f.join(Role::Machine, "mini").await;
    let mut report = machine("mini", &["app"], 1);
    report.capabilities.push("files".into());
    f.report(&m, &report).await;
    let home = tempfile::tempdir().unwrap();
    let trust = CodeTrust::Pinned(&f.fingerprint);
    let ttl = pooltime::fleet::server::auth::JOIN_TTL;
    let code = (f.auth.auth).create_join_code(Role::View, "laptop", ttl, &f.base, trust);
    let cfg = pooltime::fleet::view::join(home.path(), &code.unwrap())
        .await
        .unwrap();
    let client = Client::new(&cfg).unwrap();
    let served = links::serve(Client::new(&cfg).unwrap()).unwrap();

    // The machine: real files, read as its agent reads them.
    let work = tempfile::tempdir().unwrap();
    let root = work.path().canonicalize().unwrap();
    let at = |n: &str| root.join(n).to_string_lossy().into_owned();
    for (name, text) in [
        ("cart.png", &b"\x89PNG\r\n\x1a\nx"[..]),
        ("page.html", b"<h1>Shop</h1><img src=side.svg>"),
        ("side.svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
        ("notes.md", b"# Sizes"),
        ("plan.pdf", b"%PDF-1.4"),
    ] {
        std::fs::write(at(name), text).unwrap();
    }
    std::fs::create_dir(at("shots.png")).unwrap();
    let big = std::fs::File::create(at("big.html")).unwrap();
    big.set_len(files::MAX_FILE + 1).unwrap();
    let (serving, roots) = (f.clone(), vec![root.clone()]);
    let agent = tokio::spawn(async move {
        loop {
            let cmds: Vec<QueuedCommand> = serving
                .req("GET", "/fleet/v1/commands?wait=10", Some(&m), None)
                .await
                .json()
                .await
                .unwrap();
            for c in cmds {
                let FleetCommand::ReadFile {
                    path, offset, len, ..
                } = c.command
                else {
                    panic!("only files are asked for");
                };
                let span = offset.map(|offset| files::Span {
                    offset,
                    len: len.unwrap_or(files::MAX_SPAN),
                });
                let r = match files::read_located(&roots, &path, None, None, span) {
                    Ok(got) => CommandResult {
                        ok: true,
                        data: Some(base64::engine::general_purpose::STANDARD.encode(got.bytes)),
                        size: got.size,
                        ..Default::default()
                    },
                    Err(e) => CommandResult::err(e),
                };
                let to = format!("/fleet/v1/commands/{}/result", c.id);
                let body = Some(serde_json::to_value(&r).unwrap());
                serving.req("POST", &to, Some(&m), body).await;
            }
        }
    });

    let target = served.target("mini", "s-1", "/w").unwrap();
    let file = |label: &str, name: &str| LookAt {
        label: label.into(),
        target: at(name),
        url: format!("{}{}", target.base.as_deref().unwrap(), at(name)),
        path: Some(at(name)),
    };
    let web = LookAt {
        label: "Board".into(),
        target: "https://example.com/b".into(),
        url: "https://example.com/b".into(),
        path: None,
    };
    let of = |machine: &str, all: Vec<LookAt>| LookOpen {
        id: 1,
        machine: machine.into(),
        session: "s-1".into(),
        local: false,
        all,
    };
    let opened: Mutex<Vec<String>> = Mutex::default();
    let browser = |url: &str| {
        opened.lock().unwrap().push(url.to_owned());
        true
    };
    let http = reqwest::Client::new();
    let get = |url: String| {
        let http = http.clone();
        async move {
            let r = http.get(url).send().await.unwrap();
            assert_eq!(r.status(), 200);
            let ct = r.headers()["content-type"].to_str().unwrap().to_owned();
            (ct, r.bytes().await.unwrap())
        }
    };

    // Several: one page.
    let all = vec![
        file("The <cart>", "cart.png"),
        file("The page", "page.html"),
        file("Notes", "notes.md"),
        file("Plan", "plan.pdf"),
        file("Old one", "gone.png"),
        file("Shots", "shots.png"),
        file("Big", "big.html"),
        web.clone(),
    ];
    let (failed, any) = looks::open(&client, Some(served.clone()), &of("mini", all), browser).await;
    assert!(any);
    let why = |n: &str| failed.get(&at(n)).map(String::as_str);
    assert_eq!(why("gone.png"), Some("the file is gone"));
    assert_eq!(why("shots.png"), Some("it is a folder"));
    assert_eq!(why("big.html"), Some("it is too big"));
    assert_eq!(failed.len(), 3, "{failed:?}");
    let urls = std::mem::take(&mut *opened.lock().unwrap());
    assert_eq!(urls.len(), 1, "one page: {urls:?}");
    let whole = http.get(&urls[0]).send().await.unwrap();
    let rule = whole.headers()["content-security-policy"].to_str().unwrap();
    assert!(rule.starts_with("default-src 'none'; img-src 'self'; frame-src 'self'"));
    assert!(!rule.contains("script"), "{rule}");
    let (ct, page) = get(urls[0].clone()).await;
    assert_eq!(ct, "text/html; charset=utf-8");
    let page = String::from_utf8(page.to_vec()).unwrap();
    assert!(page.contains("The &lt;cart&gt;") && page.contains("https://example.com/b"));
    assert!(!page.contains("gone.png"), "{page}");
    // All that it shows comes from the machine.
    let srcs: Vec<&str> = page
        .split("src=\"")
        .skip(1)
        .map(|s| s.split('"').next().unwrap())
        .collect();
    let mut types = Vec::new();
    for src in &srcs {
        types.push(get((*src).to_owned()).await.0);
    }
    let types: Vec<&str> = types.iter().map(|t| t.split(';').next().unwrap()).collect();
    assert_eq!(
        types,
        ["image/png", "text/html", "text/plain", "application/pdf"]
    );
    // And what a page of the session's shows beside it.
    let side = reqwest::Url::parse(srcs[1])
        .unwrap()
        .join("side.svg")
        .unwrap();
    assert_eq!(get(side.to_string()).await.0, "image/svg+xml");

    // One: as it is. A web link asks no machine.
    let (failed, any) = looks::open(
        &client,
        Some(served.clone()),
        &of("mini", vec![file("The cart", "cart.png")]),
        browser,
    )
    .await;
    assert!(any && failed.is_empty());
    let (_, any) = looks::open(&client, None, &of("mini-9", vec![web]), browser).await;
    assert!(any);
    let urls = std::mem::take(&mut *opened.lock().unwrap());
    assert!(urls[0].ends_with("/cart.png"), "{urls:?}");
    assert_eq!(urls[1], "https://example.com/b");

    // Nothing opens where its machine is not there.
    let one = vec![file("The cart", "cart.png")];
    let (failed, any) = looks::open(&client, Some(served), &of("mini-9", one), browser).await;
    assert!(!any && opened.lock().unwrap().is_empty());
    assert_eq!(why_of(&failed), ["mini-9 is offline"]);
    agent.abort();
}

fn why_of(failed: &std::collections::HashMap<String, String>) -> Vec<&str> {
    failed.values().map(String::as_str).collect()
}
