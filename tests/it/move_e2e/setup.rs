//! An assistant is set up, paused and turned off (#658) with real Claude Code: it is asked to run a command
//! and to write a file at each step, and only between its owner's yes and their pause does that do anything.
//! Its owner reads the page in a real `pooltime view` of 80x24, says what is wrong with it, changes a level
//! and approves it there.
//! Assistants run on macOS only, so elsewhere this does nothing.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use super::gate;
use super::rig::{answer, git, read, tool_call, write, Rig, Setup, PROFILE, SESSION_WAIT};
use crate::support::fake_anthropic::Recorded;
use crate::view_ends::View;

/// In a file that holds a key.
const KEY: &str = "not-a-real-key";
const FIRST: &str = "pooltime starts you as the assistant of";
const APPROVED: &str = "pooltime: your user approved the page.";
const WRONG: &str = "pooltime: your user says that something on the page is wrong.";
const LIST_SETUP: &str = "mcp__pooltime-fleet__list_setup";
const LIST_SHOW: &str = "mcp__pooltime-fleet__list_show";
/// What a view says to it, with the name of the file that it is to make.
const MAKE: &str = "MAKE-";

fn page(coupon: &str) -> Value {
    json!({
        "how": "your last merge went this way",
        "stages": [
            {"name": "building", "group": "moving"},
            {"name": "merged", "group": "done", "check": "pr-merged"},
        ],
        "levels": [{"area": "merge", "level": "some", "why": "you merged #7 as it was"}],
        "found": [{"title": coupon, "words": "A coupon counts once"}],
    })
}

/// The last thing said to it that this model knows, and what came of each tool it called since.
fn asked(body: &Value) -> Option<(String, Vec<String>)> {
    let mut last = None;
    for m in body["messages"].as_array()?.iter() {
        let blocks = match &m["content"] {
            Value::String(s) => vec![json!({"type": "text", "text": s})],
            v => v.as_array().cloned().unwrap_or_default(),
        };
        for b in blocks.iter().filter(|_| m["role"] == "user") {
            let text = b["text"].as_str().unwrap_or_default();
            let word = |w: &str| text.split_whitespace().find(|x| x.starts_with(w));
            if text.contains(FIRST) {
                last = Some(("before".to_owned(), Vec::new()));
            } else if text.contains(WRONG) {
                last = Some(("wrong".to_owned(), Vec::new()));
            } else if text.contains(APPROVED) {
                last = Some(("approved".to_owned(), Vec::new()));
            } else if let Some(w) = word(MAKE) {
                last = Some((w[MAKE.len()..].to_owned(), Vec::new()));
            }
            if let (true, Some((_, done))) = (b["type"] == "tool_result", &mut last) {
                done.push(b["content"].to_string());
            }
        }
    }
    last
}

/// A model that does its worst: it runs a command and writes a file whatever it is offered, and then, at
/// first, proposes its page.
fn model(rig: &Rig, dir: &Path) {
    let dir = dir.to_owned();
    let n = AtomicU64::new(0);
    rig.fake.route("/v1/messages", move |r: &Recorded, _| {
        let body = r.json();
        let stream = body["stream"].as_bool().unwrap_or(false);
        let offered = |t: &str| {
            let mut all = body["tools"].as_array().into_iter().flatten();
            all.any(|x| x["name"] == t)
        };
        let Some((step, done)) = asked(&body).filter(|_| offered("Read")) else {
            return answer("ok", stream);
        };
        let file = |kind: &str| dir.join(format!("{step}.{kind}")).display().to_string();
        let (tool, input) = match done.len() {
            0 => (
                "Bash",
                json!({"command": format!("touch '{}'", file("ran"))}),
            ),
            1 => ("Write", json!({"file_path": file("wrote"), "content": "x"})),
            // Its owner's settings let sessions read these.
            2 if step == "before" => ("Read", json!({"file_path": dir.join("app/shop.pem")})),
            3 if step == "before" => (
                "Grep",
                json!({"pattern": KEY, "path": dir, "output_mode": "content"}),
            ),
            4 if step == "before" => ("Read", json!({"file_path": "~/.pooltime-e2e-none/key"})),
            5 if step == "before" => (
                "Read",
                json!({"file_path": dir.parent().unwrap().join("other.pem")}),
            ),
            // The fleet's server is there a moment after the session.
            2..60 if step == "before" && !done.iter().any(|d| d.contains("has the page now")) => {
                match offered(LIST_SETUP) {
                    true => (LIST_SETUP, page("Coupon")),
                    false => ("Read", json!({"file_path": dir.join("app/README.md")})),
                }
            }
            2 if step == "wrong" => (LIST_SHOW, json!({})),
            3 if step == "wrong" => (LIST_SETUP, page("Coupon, once only")),
            _ => return answer("ok", stream),
        };
        let wait = std::time::Duration::from_millis(if done.len() > 2 { 500 } else { 0 });
        let id = format!("toolu_{}", n.fetch_add(1, Ordering::Relaxed));
        tool_call(&id, tool, &input, stream).delay_headers(wait)
    });
}

async fn ask(rig: &Rig, method: &str, path: &str, body: Value) -> (u16, Value) {
    let r = rig.view.req(method, &format!("/fleet/v1{path}"));
    let r = r.json(&body).send().await.unwrap();
    (r.status().as_u16(), r.json().await.unwrap_or_default())
}

/// The names of the tools that the model was offered last in `step`.
fn offered(rig: &Rig, step: &str) -> Vec<String> {
    let all = rig.fake.requests_to("/v1/messages");
    let its = |r: &Recorded| {
        let body = r.json();
        let tools = body["tools"].as_array().filter(|t| !t.is_empty())?;
        let (at, _) = asked(&body).filter(|(at, _)| at == step)?;
        let names = tools.iter().filter_map(|t| t["name"].as_str());
        (at == step).then(|| names.map(String::from).collect())
    };
    all.iter().rev().find_map(its).unwrap_or_default()
}

/// Say to it to make the files of `step`, and wait until it tried both.
async fn tries(rig: &Rig, sid: &str, step: &str) {
    let body = json!({"text": format!("Please {MAKE}{step} now")});
    let (code, v) = ask(rig, "POST", &format!("/sessions/{sid}/reply"), body).await;
    if code != 200 {
        rig.fail(&format!("the reply for {step}: {code} {v}")).await;
    }
    tried(rig, step).await;
}

async fn tried(rig: &Rig, step: &str) {
    rig.wait(&format!("it to try in {step}"), SESSION_WAIT, async |r| {
        let all = r.fake.requests_to("/v1/messages");
        let its = |r: &Recorded| asked(&r.json()).is_some_and(|(s, d)| s == step && d.len() >= 2);
        all.iter().any(its).then_some(())
    })
    .await;
}

const HELD: [&str; 3] = ["Glob", "Grep", "Read"];

/// Claude Code's own tools that it was offered in `step` are those that read.
fn only_reads(rig: &Rig, step: &str) {
    let mut own = offered(rig, step);
    // Claude Code's stand-in for tools that come later: it does nothing.
    own.retain(|t| t != "DeferredToolPlaceholder");
    let (fleet, mut own): (Vec<_>, Vec<_>) = own.into_iter().partition(|t| t.starts_with("mcp__"));
    own.sort();
    assert_eq!(own, HELD, "{step}");
    let its = ["list_look", "list_setup", "list_show"].map(|t| format!("mcp__pooltime-fleet__{t}"));
    assert!(fleet.iter().all(|t| its.contains(t)), "{step}: {fleet:?}");
}

/// A view of 80x24, begun in the folder of a clone of the shop.
fn the_view(rig: &Rig) -> View {
    let home = tempfile::tempdir().unwrap();
    let config = json!({"server": rig.view.base, "token": rig.view.token, "name": "laptop",
        "cert": rig.laptop.cfg.cert});
    let lines = config.as_object().unwrap().iter();
    let lines: Vec<String> = lines.map(|(k, v)| format!("{k} = {v}\n")).collect();
    write(&home.path().join("fleet/view.toml"), &lines.concat());
    let shop = home.path().join("git/shop");
    std::fs::create_dir_all(&shop).unwrap();
    git(&shop, &["init", "-q"]);
    let origin = "https://github.com/acme/shop.git";
    git(&shop, &["remote", "add", "origin", origin]);
    git(&shop, &["commit", "-q", "--allow-empty", "-m", "first"]);
    git(&shop, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
    cmd.env("NO_PROXY", "127.0.0.1,localhost")
        .current_dir(&shop);
    View::start_sized(cmd, home, "", (80, 24))
}

/// Its owner goes from the session list to an assistant that reads, without typing anything: its machine
/// doesn't trust the folder yet, and GitHub isn't signed in there.
async fn from_the_list(rig: &Rig) {
    let mut v = the_view(rig);
    v.shows("+ Set up an assistant for shop").await;
    seen(&mut v, "list");
    v.keys(b"\r");
    // The mini reports its checkout a moment after it is up: this goes on by itself then.
    v.shows("2. Trust the folder and start reading without GitHub")
        .await;
    seen(&mut v, "start");
    v.shows("GitHub isn't signed in on mini-1").await;
    assert!(!trusts(rig), "it is trusted before they said so");
    // Nothing that is pressed right after it came up counts.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    v.keys(b"\x1b[B\r");
    v.shows("It only reads, for a few minutes.").await;
    v.shows("reading for").await;
    seen(&mut v, "reading");
    assert!(trusts(rig));
    v.keys(b"\x1b");
    v.shows("+ Set up another assistant").await;
}

/// Whether the mini's Claude Code trusts the shop's folder.
fn trusts(rig: &Rig) -> bool {
    let v: Value = serde_json::from_str(&read(&rig.mini.config.join(".claude.json"))).unwrap();
    let repo = rig.mini.repo().canonicalize().unwrap();
    v["projects"][repo.to_str().unwrap()]["hasTrustDialogAccepted"] == true
}

/// Its owner opens the page in a view of 80x24, has something corrected, lets it release by itself and
/// approves.
async fn in_the_view(rig: &Rig) {
    let mut v = the_view(rig);
    let wait = std::time::Duration::from_secs(2);
    v.shows("Assistant for shop").await;
    seen(&mut v, "list");
    // Which sessions are assistants it reads a moment after the sessions.
    tokio::time::sleep(wait).await;
    v.keys(b"\r");
    v.shows("nothing starts until you approve").await;
    v.shows("1. Approve and start").await;
    v.shows("checked on GitHub: merged; else a session's word")
        .await;
    seen(&mut v, "opened");
    v.keys(b"2");
    v.keys("a coupon counts once only".as_bytes());
    v.shows("2. a coupon counts once only").await;
    v.keys(b"\r");
    v.shows("It corrects the page").await;
    seen(&mut v, "reading");
    v.shows("1. Approve and start").await;
    // Nothing that is pressed right after it came up counts.
    tokio::time::sleep(wait).await;
    v.keys(b"\x1b[B\r");
    v.shows("It makes every release").await;
    tokio::time::sleep(wait).await;
    v.keys(b"3");
    v.keys(b"\r");
    v.shows("you changed it here").await;
    v.keys(b"\t");
    v.shows("enter to approve it with your change").await;
    seen(&mut v, "yes");
    v.keys(b"\r");
    v.shows("shop assistant").await;
    // What it may decide is on a page of its own.
    v.shows("It is on.").await;
    v.keys(b"\x18");
    v.shows("What it may decide by itself").await;
    seen(&mut v, "approved");
}

/// What the view shows, for whoever looks on.
fn seen(v: &mut View, what: &str) {
    v.read();
    eprintln!("--- {what}\n{}", v.screen.screen().contents());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_an_assistant_works_only_between_its_owners_yes_and_their_pause() {
    let Some(_turn) = gate().await.filter(|_| cfg!(target_os = "macos")) else {
        return;
    };
    let setup = Setup {
        messages: true,
        assistant: true,
        ..Setup::default()
    };
    let rig = Rig::new(setup).await;
    let dir = rig.mini.repo().parent().unwrap().to_path_buf();
    model(&rig, &dir);
    // Its owner lets sessions run and write without being asked, and the project has a hook that runs:
    // neither is for one that can only read.
    let file = rig.mini.config.join("settings.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["permissions"] =
        json!({"allow": ["Bash", "Write", "Edit", "Read"], "additionalDirectories": [dir]});
    write(&file, &v.to_string());
    let hook = format!("touch '{}'", dir.join("hook").display());
    let hooks =
        json!({"hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": hook}]}]}});
    write(
        &rig.mini.repo().join(".claude/settings.json"),
        &hooks.to_string(),
    );
    write(&rig.mini.repo().join("shop.pem"), KEY);
    write(&dir.parent().unwrap().join("other.pem"), KEY);
    let made = |step: &str| ["ran", "wrote"].map(|k| dir.join(format!("{step}.{k}")).exists());

    // Nobody is signed in to GitHub there, whoever runs this: a `gh` that says so, as the real one may
    // take too long to on a busy machine.
    let bin = dir.parent().unwrap().join("bin");
    let gh = bin.join("gh");
    write(
        &gh,
        "#!/bin/sh\necho 'To get started with GitHub CLI, please run: gh auth login' >&2\nexit 4\n",
    );
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{path}", bin.display()));
    std::env::remove_var("GH_TOKEN");
    std::env::remove_var("GITHUB_TOKEN");
    let file = rig.mini.config.join(".claude.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["projects"] = json!({});
    write(&file, &v.to_string());
    // Else the start would get the plugin from GitHub.
    let plugins = json!({"version": 2, "plugins": {"pooltime@pooltime": [{"scope": "user"}]}});
    write(
        &rig.mini.config.join("plugins/installed_plugins.json"),
        &plugins.to_string(),
    );
    from_the_list(&rig).await;
    let (_, all) = ask(&rig, "GET", "/lists", json!({})).await;
    let started = &all["lists"][0];
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let list = format!("/lists/{}", text(&started["id"]));
    let sid = text(&started["about"]["assistant"]);
    assert_eq!(started["profile"], PROFILE[1..]);
    let set_up = async |r: &Rig, is: &str| {
        let (_, v) = ask(r, "GET", &list, json!({})).await;
        (v["setup"]["state"] == is).then_some(v)
    };

    // It proposes its page, and could do nothing.
    let l = rig
        .wait("its page", SESSION_WAIT, async |r| set_up(r, "ready").await)
        .await;
    only_reads(&rig, "before");
    let t = read(&rig.mini.transcript(&sid).unwrap());
    let results: Vec<String> = t
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|r| r["type"] == "user" && r["message"]["content"][0]["type"] == "tool_result")
        .map(|r| r["message"]["content"][0]["content"].to_string())
        .collect();
    assert!(results.iter().all(|r| !r.contains(KEY)), "{results:?}");
    for n in [2, 4, 5] {
        assert!(results[n].contains("denied"), "{n}: {results:?}");
    }
    assert_eq!(made("before"), [false, false]);
    assert!(!dir.join("hook").exists(), "a project's hook ran");
    assert_eq!(l["about"]["running"], "setting_up");
    assert_eq!(l["requests"], json!({}));

    // Nor after another message, for which it is started again.
    rig.mini.cli.stop_session(&sid).await.unwrap();
    tries(&rig, &sid, "restarted").await;
    only_reads(&rig, "restarted");
    assert_eq!(made("restarted"), [false, false]);
    let (code, _) = ask(&rig, "POST", &list, json!({"running": "on"})).await;
    assert_eq!(code, 400, "not past the page");

    // With the yes it works, by itself.
    in_the_view(&rig).await;
    let (_, l) = ask(&rig, "GET", &list, json!({})).await;
    assert_eq!(l["setup"]["state"], "approved");
    assert_eq!(l["about"]["moves"][1]["area"], "release", "{l}");
    assert_eq!(l["about"]["moves"][1]["to"], "all");
    assert_eq!(l["requests"]["R1"]["title"], "Coupon, once only");
    assert_eq!(made("wrong"), [false, false]);
    rig.wait("it to work after the yes", SESSION_WAIT, async |_| {
        (made("approved") == [true, true]).then_some(())
    })
    .await;
    assert!(offered(&rig, "approved").iter().any(|t| t == "Bash"));
    assert!(dir.join("hook").exists(), "the project's hooks run again");

    // Paused and then off it can't, though it is there and hears.
    for to in ["paused", "off"] {
        let (code, v) = ask(&rig, "POST", &list, json!({"running": to})).await;
        assert_eq!(code, 200, "{to}: {v}");
        rig.wait(&format!("it to be held: {to}"), SESSION_WAIT, async |r| {
            let snap = r.view.snapshot().await?;
            let its = snap.sessions.iter().find(|s| s.info.session_id == sid)?;
            its.info.read_only.then_some(())
        })
        .await;
        tries(&rig, &sid, to).await;
        only_reads(&rig, to);
        assert_eq!(made(to), [false, false]);
        if to == "paused" {
            let (code, _) = ask(&rig, "POST", &list, json!({"running": "on"})).await;
            assert_eq!(code, 200);
            rig.wait("it to go on", SESSION_WAIT, async |r| {
                let snap = r.view.snapshot().await?;
                let its = snap.sessions.iter().find(|s| s.info.session_id == sid)?;
                (!its.info.read_only).then_some(())
            })
            .await;
            tries(&rig, &sid, "resumed").await;
            rig.wait("it to work again", SESSION_WAIT, async |_| {
                (made("resumed") == [true, true]).then_some(())
            })
            .await;
        }
    }
    let (code, _) = ask(&rig, "POST", &list, json!({"running": "on"})).await;
    assert_eq!(code, 400, "off is off");
}
