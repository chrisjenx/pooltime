//! The owner's press on what is finished, in the built `pooltime view` against the in-process fleet server:
//! closed with one key, taken back, and what is missing. Also the second `enter` for what can't be undone.

use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use super::fleet_list_page::{a_list, the_assistants_machine, the_page, tool, until_it};
use super::fleet_server::{start_in, Fleet};
use super::view_ends::View;

const DOWN: &[u8] = b"\x1b[B";

async fn a_while() {
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
}

/// The owner agrees to how work gets done, as the assistant proposed it in `C1`.
async fn agrees(f: &Fleet, v: &str, list: &str) {
    let l: Value = (f.req("GET", list, Some(v), None).await.json().await).unwrap();
    let asks = [
        "what", "why", "examples", "counted", "said", "said_in", "reading",
    ];
    let mut shown = l["changes"]["C1"].clone();
    let all = shown.as_object_mut().unwrap();
    all.retain(|k, _| asks.contains(&k.as_str()));
    let yes = json!({"shown": shown, "said": "yes"});
    let at = format!("{list}/changes/C1/answer");
    let got = f.req("POST", &at, Some(v), Some(yes)).await;
    assert_eq!(got.status(), 200, "{}", got.text().await.unwrap());
}

/// Two requests that only want the owner's yes, and one that goes on after it.
async fn finished(f: &Fleet, m: &str, v: &str, list: &str) {
    let stages = json!([
        {"name": "building", "group": "moving", "kinds": ["screen", "code"]},
        {"name": "on the test shop", "group": "moving"},
        {"name": "you look", "group": "yours"},
        {"name": "released", "group": "done", "kinds": ["code"]},
    ]);
    let why = "So that the list says where each thing is.";
    tool(f, m, "list_propose", json!({"stages": stages, "why": why})).await;
    agrees(f, v, list).await;
    for (i, (title, kind)) in [
        ("Postcode check", "code"),
        ("Faster search", "screen"),
        ("Wish list", "screen"),
    ]
    .into_iter()
    .enumerate()
    {
        let r = format!("R{}", i + 1);
        let add = json!({"title": title, "words": title, "kind": kind, "own": "seen in the shop"});
        tool(f, m, "list_add", add).await;
        let live = json!({"request": r, "live": "test shop 7"});
        tool(f, m, "list_set", live).await;
        for stage in ["building", "on the test shop"] {
            let pass = json!({"request": r, "stage": stage, "proof": "all tests pass"});
            tool(f, m, "list_pass", pass).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_finished_is_closed_with_one_key_and_taken_back() {
    let f = start_in(|dir| Settings {
        fleet_db: Some(dir.join("fleet.db")),
        stale_after: std::time::Duration::from_secs(3600),
        ..Settings::default()
    })
    .await;
    let m = f.join(Role::Machine, "mini").await;
    f.report(&m, &the_assistants_machine()).await;
    let v = f.join(Role::View, "owner").await;
    let list = a_list(&f, &v).await;
    finished(&f, &m, &v, &list).await;
    let request = async |n: u64| -> Value {
        let got = f.req("GET", &list, Some(&v), None).await;
        let l: Value = got.json().await.unwrap();
        l["requests"][format!("R{n}")].clone()
    };
    let shows = |what: &'static str| {
        move |view: &mut View| {
            view.read();
            view.screen.screen().contents().contains(what)
        }
    };

    // Their step in the middle: it goes on, and isn't closed.
    let mut view = the_page(&f, "1 to answer · 2 to close").await;
    view.shows("? Postcode check: fine to go on?   on the test shop since")
        .await;
    view.shows("1 fine, go on to released").await;
    view.keys(b"1");
    view.shows("✓ Postcode check   you said fine just now · then: released")
        .await;
    until_it("only the two are left", &mut view, |v| {
        v.read();
        let row = v.screen.screen().contents();
        let row = row.lines().next().unwrap().to_owned();
        row.contains("2 to close") && !row.contains("to answer")
    })
    .await;
    let r = request(1).await;
    assert!(r["passed"]["you look"].is_object() && r["closed_at"].is_null());

    // The next one is closed, taken back and closed again.
    view.keys(DOWN);
    view.shows("❯ Wish list").await;
    view.keys(b"1");
    view.shows("closed just now").await;
    view.shows("Finished: fine to close?  1").await;
    a_while().await;
    assert!(request(3).await["closed_at"].is_u64());
    view.keys(b"\r");
    until_it(
        "it is back",
        &mut view,
        shows("Finished: fine to close?  2"),
    )
    .await;
    view.shows("1 fine, close it · 2 something is missing")
        .await;
    assert!(request(3).await["closed_at"].is_null());
    view.keys(b"1");
    view.shows("Finished: fine to close?  1").await;

    // Of the last one something is missing: that is no yes, and it is work again.
    view.keys(DOWN);
    view.shows("❯ Faster search").await;
    view.keys(b"2");
    view.shows("✎ what is missing?").await;
    view.keys(b"it can't be shared");
    view.shows("enter to tell the assistant what is missing")
        .await;
    view.keys(b"\r");
    let under_work = |v: &mut View| {
        v.read();
        let all = v.screen.screen().contents();
        let at = |t: &str| all.find(t);
        !all.contains("to close") && at("Faster search") > at(" Work ─")
    };
    until_it("it is under Work", &mut view, under_work).await;
    let r = request(2).await;
    assert!(r["missing"].is_object() && r["closed_at"].is_null(), "{r}");
    // The closed one left by itself.
    let gone = |v: &mut View| !shows("Wish list")(v);
    until_it("it left", &mut view, gone).await;
    assert!(request(3).await["closed_at"].is_u64());

    // What can't be undone takes a second `enter`.
    let ask = json!({"text": "Delete the old carts?", "kind": "data", "areas": {}, "yes": 1,
        "for_good": true, "options": [{"label": "Delete them"}, {"label": "Keep them"}]});
    tool(&f, &m, "list_ask", ask).await;
    view.shows("? Delete the old carts?").await;
    view.keys(b"\x1b[5~");
    view.keys(b"\r");
    view.shows("2 Keep them").await;
    a_while().await;
    view.keys(b"1");
    view.shows("enter to answer: Delete them").await;
    view.keys(b"\r");
    view.shows("can't be undone: enter once more to answer “Delete them”")
        .await;
    a_while().await;
    let answer = async || -> Value {
        let got = f.req("GET", &list, Some(&v), None).await;
        let l: Value = got.json().await.unwrap();
        l["questions"]["Q1"]["answer"].clone()
    };
    assert!(answer().await.is_null());
    view.keys(b"\r");
    view.shows("✓ Delete the old carts?").await;
    view.shows("not read yet").await;
    assert_eq!(answer().await["picked"], 1);
}
