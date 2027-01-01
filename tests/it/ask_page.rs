//! A question answered on its page in the browser: the built `pooltime view` opens the page, the test
//! calls the view as the page does, and the session's own hook gets the words with the pasted picture.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pooltime::fleet::server::auth::{CodeTrust, Role, JOIN_TTL};
use pooltime::fleet::server::uploads::UploadSettings;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use super::dialog_hook::{printed, Home, SID};
use super::fleet_list_page::{a_list, the_assistants_machine, tool};
use super::fleet_server::{start_in, Fleet};
use super::view_ends::View;
use crate::support::{eventually, until};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\na picture that was pasted";

/// A fleet server that takes pictures.
pub(crate) async fn fleet() -> Fleet {
    start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        uploads: Some(UploadSettings::under(dir.join("uploads"))),
        ..Settings::default()
    })
    .await
}

/// The built view, whose browser is a script that notes what it was to open in the file returned.
pub(crate) async fn view(f: &Fleet) -> (View, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let trust = CodeTrust::Pinned(&f.fingerprint);
    let code = (f.auth.auth)
        .create_join_code(Role::View, "desk", JOIN_TTL, &f.base, trust)
        .unwrap();
    pooltime::fleet::view::client::join(&home.path().join("fleet"), &code)
        .await
        .unwrap();
    let (bin, opened) = (home.path().join("bin"), home.path().join("opened"));
    std::fs::create_dir(&bin).unwrap();
    for name in ["open", "xdg-open"] {
        let script = format!("#!/bin/sh\nprintf %s \"$1\" > '{}'\n", opened.display());
        std::fs::write(bin.join(name), script).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
    cmd.env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("NO_PROXY", "127.0.0.1")
        .env("DISPLAY", ":0");
    for v in [
        "SSH_TTY",
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "POOLTIME_NO_BROWSER",
    ] {
        cmd.env_remove(v);
    }
    (View::start_by(cmd, home, &f.base), opened)
}

/// What the script in the page has: its port and its key.
struct Page {
    port: u64,
    key: String,
    http: reqwest::Client,
}

impl Page {
    fn read(file: &Path) -> Page {
        let mode = std::fs::metadata(file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "only the owner's");
        let html = std::fs::read_to_string(file).unwrap();
        let (_, with) = html.split_once("id=\"with\">").unwrap();
        let with: Value = serde_json::from_str(with.split_once("</script>").unwrap().0).unwrap();
        Page {
            port: with["port"].as_u64().unwrap(),
            key: with["key"].as_str().unwrap().into(),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    async fn call(&self, origin: &str, what: &str, body: impl Into<reqwest::Body>) -> (u16, Value) {
        let url = format!("http://127.0.0.1:{}/{what}", self.port);
        let r = (self.http.post(url))
            .header("origin", origin)
            .header("x-pooltime-key", &self.key)
            .header("x-pooltime-page", "the-only-page")
            .body(body)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, {
            let t = r.text().await.unwrap();
            serde_json::from_str(&t).unwrap_or(json!(t))
        })
    }
}

/// The file that the view opened in the browser.
async fn opens(view: &mut View, opened: &Path) -> PathBuf {
    let (long, often) = (Duration::from_secs(60), Duration::from_millis(100));
    until("the page", long, often, async || {
        view.read();
        let file = std::fs::read_to_string(opened).ok()?;
        let file = file.strip_prefix("file://")?;
        (!file.is_empty()).then(|| PathBuf::from(file))
    })
    .await
}

/// A list's question with its page open in the view: answered in the browser it has the answer there, without
/// a key and before the assistant has read it; and changed there, it has that in the browser.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_shows_in_the_open_view_and_one_from_there_in_the_browser() {
    let f = fleet().await;
    let m = f.join(Role::Machine, "mini").await;
    f.report(&m, &the_assistants_machine()).await;
    let owner = f.join(Role::View, "owner").await;
    a_list(&f, &owner).await;
    let ask = json!({"text": "Show the old price?", "kind": "look", "areas": {},
        "options": [{"label": "Yes", "text": "small"}, {"label": "Only in the sale"}]});
    tool(&f, &m, "list_ask", ask).await;
    let (mut view, opened) = view(&f).await;
    view.shows("Shop: assistant").await;
    let (long, often) = (Duration::from_secs(60), Duration::from_millis(100));
    until("its page", long, Duration::from_secs(2), async || {
        view.read();
        let there = view.screen.screen().contents().contains("1 to answer");
        if !there {
            view.keys(b"\r");
        }
        there.then_some(())
    })
    .await;
    view.keys(b"\x10");
    let page = Page::read(&opens(&mut view, &opened).await);
    let now = page.call("null", "now", "{}").await.1;
    let answer = |n: u8| {
        let given = json!({"version": now["ask"]["version"], "answers": [{"picked": [n]}]});
        given.to_string()
    };
    until("it to be taken", long, often, async || {
        let (_, got) = page.call("null", "answer", answer(2)).await;
        (got["state"] == "sent").then_some(())
    })
    .await;
    view.shows("✓ Show the old price?  Only in the sale").await;
    view.shows("waits for the assistant").await;
    assert!(!view.screen.screen().contents().contains("1 Yes"));

    // Now the other way round.
    view.keys(b"\r");
    view.shows("1 Yes").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    view.keys(b"1");
    view.shows("enter to answer: Yes").await;
    view.keys(b"\r");
    until("the browser to have it", long, often, async || {
        view.read();
        let (_, now) = page.call("null", "now", "{}").await;
        (now == json!({"state": "there", "said": "Yes", "ask": now["ask"]})
            || now["ask"]["answer"]["text"] == "Yes")
            .then_some(())
    })
    .await;
    let (status, why) = page.call("null", "answer", answer(2)).await;
    assert_eq!(status, 409, "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_answered_in_the_browser_reaches_its_session_with_the_pasted_picture() {
    let f = fleet().await;
    let mut home = Home::new();
    home.join(&f).await;
    let questions = json!([{"question": "Build the card like this?", "header": "Card", "options": [
        {"label": "Yes", "description": "I merge it"}, {"label": "No"}]}]);
    home.row(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t1", "name": "AskUserQuestion",
         "input": {"questions": questions}}]}}));
    let _agent = home.serves();
    let phone = f.join(Role::View, "phone").await;
    let hook = home.hook(&questions);
    eventually("the hook waits beside the dialog", || async {
        let r = f.req("GET", "/fleet/v1/sessions", Some(&phone), None).await;
        let snap: Value = r.json().await.unwrap_or(Value::Null);
        let all = snap["sessions"].as_array().cloned().unwrap_or_default();
        (all.iter()).any(|s| s["session_id"] == SID && s["dialog_hook"] == "t1")
    })
    .await;

    let (mut view, opened) = view(&f).await;
    view.shows("cards").await;
    view.keys(b"\x10");
    let (long, often) = (Duration::from_secs(60), Duration::from_millis(100));
    let file = opens(&mut view, &opened).await;
    let page = Page::read(&file);

    // Another web page has the key and still gets nothing.
    let (status, _) = page.call("https://shop.example", "now", "{}").await;
    assert_eq!(status, 403);
    let now = until("the question", long, often, async || {
        let (status, now) = page.call("null", "now", "{}").await;
        (status == 200 && now["state"] == "open").then_some(now)
    })
    .await;
    assert!(!file.exists(), "gone once the page was shown");
    let ask = &now["ask"];
    assert_eq!(ask["questions"][0]["text"], "Build the card like this?");
    let (status, picture) = page.call("null", "picture", PNG).await;
    assert_eq!(status, 200, "{picture}");
    let given = json!({"version": ask["version"], "answers": [
        {"picked": [1], "words": "but in this green", "pictures": [picture["id"]]}]});
    let (status, _) = (page.call("https://shop.example", "answer", given.to_string())).await;
    assert_eq!(status, 403);
    let owner = async {
        // Refused for the first moment that the page is up.
        let (status, sent) = until("it to be taken", long, often, async || {
            let got = page.call("null", "answer", given.to_string()).await;
            (got.1 != "Not sent yet. Press Send again.").then_some(got)
        })
        .await;
        assert_eq!((status, &sent["state"]), (200, &json!("sent")), "{sent}");
    };
    let session = async {
        let out: Value = serde_json::from_str(&printed(hook).await).unwrap();
        let answers = &out["hookSpecificOutput"]["decision"]["updatedInput"]["answers"];
        home.row(json!({"type": "user", "toolUseResult": {"answers": answers},
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "x"}]}}));
        answers["Build the card like this?"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let (said, ()) = tokio::join!(session, owner);
    assert!(said.starts_with("Yes — but in this green\n"), "{said}");
    let (_, name) = said.split_once("[Image #1: ").unwrap();
    let there = home.root.join(name.trim_end().trim_end_matches(']'));
    assert_eq!(std::fs::read(&there).unwrap(), PNG, "{said}");
    view.shows("cards has your answer").await;

    // It is over: the same answer again goes nowhere.
    let (status, again) = page.call("null", "answer", given.to_string()).await;
    assert!(
        status != 200 || again["state"] == "sent",
        "{status} {again}"
    );
}
