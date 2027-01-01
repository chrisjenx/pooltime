//! The page's calls against a made-up fleet server: who may send an answer, and what reaches whom.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::Path;
use axum::http::HeaderMap;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};

use super::super::client::ViewConfig;
use super::super::links;
use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nmade up";

/// A fleet server: what it says, and what it was sent.
#[derive(Clone, Default)]
struct Fake {
    snapshot: Arc<Mutex<Value>>,
    dialog: Arc<Mutex<Value>>,
    /// What a look at a session says instead, where it has no dialog.
    wrote: Arc<Mutex<Value>>,
    /// What its session said that belongs to it.
    belongs: Arc<Mutex<Value>>,
    board: Arc<Mutex<Value>>,
    list: Arc<Mutex<Value>>,
    /// Each write, with where it went.
    got: Arc<Mutex<Vec<(String, Value)>>>,
    /// How long a reply takes, and to read a dialog.
    slow: Arc<Mutex<Duration>>,
    slow_read: Arc<Mutex<Duration>>,
    /// The next answer to a list is taken, and nothing is heard of it.
    lost: Arc<Mutex<bool>>,
    /// The replies that began to come.
    began: Arc<Mutex<usize>>,
    /// What a reply is refused with.
    refuses: Arc<Mutex<Option<(u16, Value)>>>,
}

fn machine(name: &str) -> Value {
    let info = crate::fleet::proto::MachineInfo {
        name: name.into(),
        online: true,
        capabilities: ["shown_answers", "reply_once", "uploads"]
            .map(str::to_owned)
            .into(),
        ..Default::default()
    };
    serde_json::to_value(info).unwrap()
}

fn cards() -> Value {
    json!({"machine": "mini-1", "session_id": "s-cards", "name": "Shop: cards", "project": "acme/shop",
        "profile": "claude", "state": "blocked", "dialog": "toolu_1", "dialog_hook": "toolu_1"})
}

fn lead() -> Value {
    json!({"machine": "mini-2", "session_id": "s-lead", "name": "Shop", "project": "acme/shop",
        "profile": "claude", "state": "working",
        "board": {"title": "shop", "waiting": 1, "version": "1", "path": "/jobs/1/tmp/board.json", "live": true}})
}

fn one(text: &str) -> Value {
    json!({"question": text, "options": [
        {"label": "Yes", "description": "I merge it"}, {"label": "No"}]})
}

impl Fake {
    fn new() -> Fake {
        let f = Fake::default();
        *f.snapshot.lock().unwrap() = json!({"machines": [machine("mini-1"), machine("mini-2")],
            "sessions": [cards(), lead()], "server_capabilities": ["reply_as_shown", "reply_once", "uploads"]});
        *f.belongs.lock().unwrap() = json!([]);
        *f.dialog.lock().unwrap() = json!([one("Build the card like this?")]);
        f
    }

    fn sent(&self) -> Vec<(String, Value)> {
        self.got.lock().unwrap().clone()
    }

    fn session(&self, i: usize, key: &str, v: Value) {
        self.snapshot.lock().unwrap()["sessions"][i][key] = v;
    }

    async fn serve(&self) -> String {
        let f = self.clone();
        let snapshot = async move || Json(f.snapshot.lock().unwrap().clone());
        let f = self.clone();
        let peek = async move |Path(id): Path<String>| {
            let slow = *f.slow_read.lock().unwrap();
            tokio::time::sleep(slow).await;
            let q =
                json!({"tool_use_id": "toolu_1", "questions": f.dialog.lock().unwrap().clone()});
            let belongs = f.belongs.lock().unwrap().clone();
            let wrote = f.wrote.lock().unwrap().clone();
            if !wrote.is_null() {
                return Json(json!({"machine": "mini-1", "result": {"ok": true, "peek": wrote}}));
            }
            Json(json!({"machine": "mini-1", "result": {"ok": true,
                "peek": {"session_id": id, "question": q, "belongs": belongs}}}))
        };
        let f = self.clone();
        let reply = async move |Path(id): Path<String>, Json(b): Json<Value>| {
            *f.began.lock().unwrap() += 1;
            let slow = *f.slow.lock().unwrap();
            tokio::time::sleep(slow).await;
            f.got.lock().unwrap().push((format!("reply {id}"), b));
            match f.refuses.lock().unwrap().clone() {
                Some((status, why)) => {
                    (StatusCode::from_u16(status).unwrap(), Json(why)).into_response()
                }
                None => Json(json!({"machine": "m", "result": {"ok": true}})).into_response(),
            }
        };
        let f = self.clone();
        let file = async move || f.board.lock().unwrap().to_string();
        let f = self.clone();
        let list = async move || match f.list.lock().unwrap().clone() {
            Value::Null => StatusCode::NOT_FOUND.into_response(),
            l => Json(l).into_response(),
        };
        let f = self.clone();
        let answer = async move |Path((id, q)): Path<(String, String)>, Json(b): Json<Value>| {
            f.got.lock().unwrap().push((format!("list {id} {q}"), b));
            if f.list.lock().unwrap().is_null() {
                return StatusCode::NOT_FOUND.into_response();
            }
            match std::mem::take(&mut *f.lost.lock().unwrap()) {
                true => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                false => Json(json!({"rev": 2})).into_response(),
            }
        };
        let f = self.clone();
        let status = |state: &str| {
            json!({"upload_id": "u1", "name": "n", "size": 1, "sha256": "", "mime": "", "chunk_size": 6,
                "chunks": 3, "received": [], "state": state, "path": ".pooltime-uploads/answer-1.png"})
        };
        let start = async move |Path(id): Path<String>, Json(b): Json<Value>| {
            f.got.lock().unwrap().push((format!("upload {id}"), b));
            Json(status("receiving"))
        };
        let f = self.clone();
        let chunk = async move |Path((_, i)): Path<(String, u32)>, b: Bytes| {
            let b = String::from_utf8_lossy(&b).into_owned();
            f.got.lock().unwrap().push((format!("chunk {i}"), json!(b)));
        };
        let app = Router::new()
            .route("/fleet/v1/sessions", get(snapshot))
            .route("/fleet/v1/sessions/{id}/peek", post(peek))
            .route("/fleet/v1/sessions/{id}/reply", post(reply))
            .route("/fleet/v1/sessions/{id}/uploads", post(start))
            .route("/fleet/v1/uploads/{id}/chunks/{i}", put(chunk))
            .route(
                "/fleet/v1/uploads/{id}/finish",
                post(async move || Json(status("done"))),
            )
            .route("/fleet/v1/files/{machine}", get(file))
            .route("/fleet/v1/lists/{id}", get(list))
            .route("/fleet/v1/lists/{id}/questions/{q}/answer", post(answer))
            .route(
                "/fleet/v1/lists/{id}/questions/{q}/pictures/{n}",
                get(async |Path((id, q, n)): Path<(String, String, String)>| {
                    format!("copy {id} {q} {n}")
                }),
            )
            .route("/fleet/v1/dialogs/begun", post(async || ()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }
}

/// A page, as the script in it calls the view.
struct Tab {
    port: u16,
    key: String,
    who: String,
    pages: Pages,
    /// The step that the page says it is on.
    step: usize,
    told: Arc<Mutex<Vec<Tell>>>,
    /// What the view hears of the fleet's sessions.
    listed: watch::Sender<Option<Arc<Snapshot>>>,
    file: PathBuf,
    dir: tempfile::TempDir,
    http: reqwest::Client,
}

impl Tab {
    async fn of(f: &Fake, of: Of) -> Tab {
        Tab::on(f, of, None).await
    }

    /// A page opened from the assistant's page of `list`, where that is given.
    async fn on(f: &Fake, of: Of, list: Option<&str>) -> Tab {
        let dir = tempfile::tempdir().unwrap();
        let cert = dir.path().join("cert.pem");
        let key = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        std::fs::write(&cert, key.cert.pem()).unwrap();
        let client = Client::new(&ViewConfig {
            server: f.serve().await,
            token: "t".into(),
            name: "desk".into(),
            cert,
            trust: Default::default(),
        })
        .unwrap();
        let told: Arc<Mutex<Vec<Tell>>> = Arc::default();
        let to = told.clone();
        let tell = move |t| to.lock().unwrap().push(t);
        let links = links::serve(client.clone()).unwrap();
        let (listed, its) = watch::channel(None);
        let pages = Pages::new(client, links, its, dir.path().into(), tell);
        let (key, file) = pages.make(of, list.map(str::to_owned)).await.unwrap();
        Tab {
            port: *pages.0.port.get().unwrap(),
            key,
            who: "page-one".into(),
            pages,
            step: 0,
            told,
            listed,
            file,
            dir,
            http: reqwest::Client::new(),
        }
    }

    async fn dialog(f: &Fake) -> Tab {
        let (session, dialog) = ("s-cards".into(), "toolu_1".into());
        Tab::of(
            f,
            Of::Dialog {
                session,
                dialog,
                of: None,
            },
        )
        .await
    }

    async fn list(f: &Fake) -> Tab {
        let (list, n) = ("l1".into(), 7);
        Tab::of(f, Of::List { list, n }).await
    }

    async fn board(f: &Fake) -> Tab {
        let (session, id) = ("s-lead".into(), Some("Q29".into()));
        Tab::of(f, Of::Board { session, id }).await
    }

    fn headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in [("origin", "null"), (KEY, &self.key), (WHO, &self.who)] {
            h.insert(axum::http::HeaderName::from_static(k), v.parse().unwrap());
        }
        h.insert("x-pooltime-step", self.step.into());
        h
    }

    async fn send(&self, what: &str, h: HeaderMap, body: impl Into<reqwest::Body>) -> (u16, Value) {
        let url = format!("http://127.0.0.1:{}/{what}", self.port);
        let r = self
            .http
            .post(url)
            .headers(h)
            .body(body)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(json!(text)))
    }

    async fn call(&self, what: &str, body: Value) -> (u16, Value) {
        self.send(what, self.headers(), body.to_string()).await
    }

    async fn now(&self) -> Value {
        let (status, v) = self.call("now", json!({})).await;
        assert_eq!(status, 200, "{v}");
        v
    }

    async fn version(&self) -> String {
        self.now().await["ask"]["version"].as_str().unwrap().into()
    }

    /// The page is up for long enough to take an answer.
    fn settled(&self) {
        for p in self.pages.slots() {
            let mut n = p.now();
            n.came_up = n.came_up.and_then(|t| t.checked_sub(SETTLED));
        }
    }

    async fn answer(&self, given: Value) -> (u16, Value) {
        let version = self.version().await;
        self.settled();
        self.call("answer", json!({"version": version, "answers": [given]}))
            .await
    }

    /// Wait until the page is told `state`.
    async fn comes_to(&self, state: &str) -> Value {
        let mut last = Value::Null;
        for _ in 0..200 {
            last = self.now().await;
            if last["state"] == state {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("not {state}: {last}");
    }

    /// The question is read again at the next call.
    fn later(&self) {
        for p in self.pages.slots() {
            p.now().read_at = None;
        }
    }
}

async fn until(is: impl Fn() -> bool) {
    let all = async {
        while !is() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let got = tokio::time::timeout(Duration::from_secs(20), all).await;
    got.expect("in time");
}

#[tokio::test]
async fn an_answer_with_a_pasted_picture_reaches_the_dialog_that_was_shown() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    let ask = &t.now().await["ask"];
    assert_eq!(
        (&ask["who"], &ask["machine"]),
        (&json!("Shop: cards"), &json!("mini-1"))
    );
    assert_eq!(ask["questions"][0]["options"][0]["text"], "I merge it");
    let (status, id) = t.send("picture", t.headers(), PNG).await;
    assert_eq!(status, 200, "{id}");
    let given = json!({"picked": [1], "words": "but in this green", "pictures": [id["id"]]});
    let (status, v) = t.answer(given).await;
    assert_eq!((status, &v["state"]), (200, &json!("sent")), "{v}");
    let sent = f.sent();
    assert_eq!(sent[0].0, "upload s-cards");
    assert_eq!(sent[0].1["name"], "answer-1.png");
    let chunks: Vec<_> = sent
        .iter()
        .filter(|(w, _)| w.starts_with("chunk"))
        .collect();
    assert_eq!(chunks.len(), 3, "in parts of the server's size");
    let (to, reply) = sent.last().unwrap();
    assert_eq!(
        (to.as_str(), &reply["dialog"]),
        ("reply s-cards", &json!("toolu_1"))
    );
    // Never a plain yes.
    assert_eq!(reply["answers"][0]["picked"], Value::Null);
    let words = "Yes — but in this green\n[Image #1: .pooltime-uploads/answer-1.png]";
    assert_eq!(reply["answers"][0]["words"], words);
    assert_eq!(reply["shown"][0]["question"], "Build the card like this?");
    assert_eq!(
        sent.iter().filter(|(w, _)| w.starts_with("reply")).count(),
        1
    );
}

#[tokio::test]
async fn an_option_alone_is_that_option() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    t.answer(json!({"picked": [2]})).await;
    t.comes_to("sent").await;
    let answer = &f.sent()[0].1["answers"][0];
    assert_eq!(
        (&answer["picked"], &answer["words"]),
        (&json!(["No"]), &Value::Null)
    );
}

/// Nothing but the page that the view opened can send, whatever else it knows.
#[tokio::test]
async fn nobody_without_the_key_or_from_elsewhere_sends_or_reads_anything() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    let version = t.version().await;
    let body = json!({"version": version, "answers": [{"picked": [1]}]}).to_string();
    let with = |k: &'static str, v: Option<&str>| {
        let mut h = t.headers();
        h.remove(k);
        if let Some(v) = v {
            h.insert(k, v.parse().unwrap());
        }
        h
    };
    let own = format!("http://127.0.0.1:{}", t.port);
    let rebound = format!("shop.example:{}", t.port);
    let localhost = format!("localhost:{}", t.port);
    let tries = [
        (
            "no key, as a sandboxed frame of any website",
            with(KEY, None),
        ),
        ("another key", with(KEY, Some(&"0".repeat(64)))),
        ("no page", with(WHO, None)),
        (
            "another web page",
            with("origin", Some("https://shop.example")),
        ),
        (
            "a page on a port of this computer",
            with("origin", Some("http://127.0.0.1:3000")),
        ),
        ("a page on this very port", with("origin", Some(&own))),
        ("no origin, as a program has none", with("origin", None)),
        (
            "a name rebound to this computer",
            with("host", Some(&rebound)),
        ),
        ("localhost", with("host", Some(&localhost))),
    ];
    for (who, h) in tries {
        for what in ["answer", "now", "shown", "picture", "back"] {
            let (status, v) = t.send(what, h.clone(), body.clone()).await;
            assert_eq!((status, v), (403, json!("")), "{who}: {what}");
        }
    }
    // A form sends no header of its own, and its answer is told to nobody.
    let url = format!("{own}/answer");
    let form = t
        .http
        .post(&url)
        .header("origin", "null")
        .header("content-type", "application/x-www-form-urlencoded")
        .body("answers=1")
        .send()
        .await;
    assert_eq!(form.unwrap().status(), 403);
    assert_eq!(
        t.http
            .get(&own)
            .header("origin", "null")
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    // What a browser asks first is told no more than what a file may send.
    let ask = |origin: &str| {
        t.http
            .request(Method::OPTIONS, &url)
            .header("origin", origin)
            .send()
    };
    let ok = ask("null").await.unwrap();
    assert_eq!(
        (
            ok.status().as_u16(),
            &ok.headers()["access-control-allow-origin"]
        ),
        (204, &HeaderValue::from_static("null"))
    );
    let no = ask("https://shop.example").await.unwrap();
    assert!(no.status() == 403 && no.headers().get("access-control-allow-origin").is_none());
    assert!(f.sent().is_empty());
    assert_eq!(
        t.now().await["state"],
        "open",
        "and none of it did anything"
    );
}

#[tokio::test]
async fn a_key_is_for_one_question_and_one_page() {
    let f = Fake::new();
    let mut t = Tab::dialog(&f).await;
    let text = std::fs::read_to_string(&t.file).unwrap();
    assert!(text.contains(&t.key) && !text.contains("Build the card"));
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&t.file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(t
        .file
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with(".page.tmp-"));
    // None so soon: where a browser had read the file already, its page ends the key before that.
    let version = t.version().await;
    for p in t.pages.slots() {
        // However long this took.
        p.now().came_up = Some(Instant::now());
    }
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    let (status, why) = t.call("answer", body.clone()).await;
    assert_eq!(
        (status, why),
        (409, json!("Not sent yet. Press Send again."))
    );
    assert!(!t.file.exists(), "gone once its page is up");
    // Somebody had the file too: nothing goes any more, and the owner hears of it.
    let first = std::mem::replace(&mut t.who, "page-two".into());
    assert_eq!(t.call("now", json!({})).await.0, 403);
    t.who = first;
    t.settled();
    assert_eq!(t.call("answer", body).await.0, 403, "nor the first page");
    assert!(f.sent().is_empty());
    let told = t.told.lock().unwrap();
    assert!(matches!(&told[..], [Tell::Trouble(t)] if t.contains("opened twice")));
}

#[tokio::test(start_paused = true)]
async fn a_key_that_no_page_used_ends() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ViewConfig {
        server: "https://fleet.example".into(),
        token: "t".into(),
        name: "desk".into(),
        cert: dir.path().join("none"),
        trust: crate::fleet::tls::Trust::System,
    };
    let client = Client::new(&cfg).unwrap();
    let links = links::serve(client.clone()).unwrap();
    let listed = watch::channel(None).1;
    let pages = Pages::new(client, links, listed, dir.path().into(), |_| {});
    let of = Of::Board {
        session: "s".into(),
        id: None,
    };
    let (_, file) = pages.make(of, None).await.unwrap();
    assert!(file.exists() && pages.all().len() == 1);
    tokio::time::sleep(COMES_UP + Duration::from_secs(1)).await;
    assert!(!file.exists() && pages.all().is_empty());
}

#[tokio::test]
async fn an_answer_to_a_question_that_is_over_is_refused() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    let version = t.version().await;
    t.settled();
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    // Answered in its session, which the page has not heard of when Send is pressed.
    f.session(0, "dialog", Value::Null);
    f.session(0, "dialog_hook", Value::Null);
    let (status, over) = t.call("answer", body.clone()).await;
    assert_eq!((status, &over["state"]), (200, &json!("over")), "{over}");
    let why = over["why"].as_str().unwrap();
    assert!(why.contains("answered in its session"), "{why}");
    assert_eq!(t.call("answer", body).await.0, 409);
    assert!(f.sent().is_empty());
    let told = t.told.lock().unwrap();
    assert!(matches!(&told[..], [Tell::Goes(a), Tell::Back(b)] if a.id == b.id));
}

/// It couldn't be handed over: it is tried again, until the owner takes it back.
#[tokio::test]
async fn an_answer_that_waits_can_be_taken_back() {
    let f = Fake::new();
    *f.refuses.lock().unwrap() = Some((503, json!({"error": "it is busy", "code": "try_again"})));
    let t = Tab::dialog(&f).await;
    let (_, v) = t.answer(json!({"picked": [1]})).await;
    assert_eq!(
        (&v["state"], &v["back"]),
        (&json!("waiting"), &json!(true)),
        "{v}"
    );
    assert!(t.pages.going());
    let (_, v) = t.call("back", json!({})).await;
    assert_eq!(v["state"], "open");
    // The view hears of it without waiting for the next try.
    let told = || {
        let told = t.told.lock().unwrap();
        matches!(&told[..], [Tell::Goes(a), Tell::Waits { id, back: true }, Tell::Back(_)] if a.id == *id)
    };
    until(told).await;
    assert_eq!(f.sent().len(), 1);

    // And in the view, also when its page is closed.
    let t = Tab::dialog(&f).await;
    t.answer(json!({"picked": [1]})).await;
    let Tell::Goes(goes) = t.told.lock().unwrap()[0].clone() else {
        panic!("it goes");
    };
    assert!(t.pages.take_back(&goes.id) && !t.pages.going());
    assert!(!t.pages.take_back(&goes.id), "it waits no more");
    assert_eq!(t.now().await["state"], "open");
    until(|| matches!(t.told.lock().unwrap().last(), Some(Tell::Back(_)))).await;
    assert_eq!(f.sent().len(), 2);
}

/// Nothing is heard of a list's answer: the next try never takes the place of one given since.
#[tokio::test]
async fn a_lists_answer_tried_again_replaces_no_later_one() {
    for (given, has, sends) in [
        // It had arrived.
        (json!({"picked": [2]}), json!({"picked": 2}), false),
        (
            json!({"picked": [2], "words": " in\u{200b} green "}),
            json!({"words": "No — in\u{200b} green"}),
            false,
        ),
        // Another one was given since.
        (json!({"picked": [2]}), json!({"picked": 1}), false),
        (json!({"picked": [2]}), json!({"words": "No, wait"}), false),
        // It had not.
        (json!({"picked": [2]}), Value::Null, true),
    ] {
        let f = Fake::new();
        *f.list.lock().unwrap() = a_list(false);
        *f.lost.lock().unwrap() = true;
        let t = Tab::list(&f).await;
        let (_, waits) = t.answer(given.clone()).await;
        assert_eq!(
            (&waits["state"], &waits["back"]),
            (&json!("waiting"), &json!(false))
        );
        let ours = has.is_null() || {
            let a = &f.sent()[0].1;
            a["picked"] == has["picked"]
                && a["words"].as_str().map(str::trim) == has["words"].as_str()
        };
        if !has.is_null() {
            let mut list = f.list.lock().unwrap();
            let mut a = has.clone();
            (a["at"], a["source"]) = (json!(2), json!("pressed"));
            // Words are a message of the list's.
            if let Some(words) = a.as_object_mut().unwrap().remove("words") {
                list["messages"]["M1"] = json!({"text": words, "at": 2, "source": "pressed"});
                a["message"] = json!(1);
            }
            list["questions"]["Q7"]["answer"] = a;
            list["rev"] = json!(9);
        }
        // The page hears of it, whatever it reads next.
        let version = waits["ask"]["version"].clone();
        let mut is = waits.clone();
        is.as_object_mut().unwrap().remove("ask");
        let mut heard = Vec::new();
        for _ in 0..4 {
            let (_, mut now) = t.call("now", json!({"version": version, "is": is})).await;
            let now_ = now.as_object_mut().unwrap();
            let (ask, note) = (now_.remove("ask"), now_.remove("note"));
            heard.push((now["state"].clone(), note.is_some()));
            is = now;
            if ask.is_some() || heard.last().unwrap().0 == "sent" {
                break;
            }
        }
        let last = if ours {
            ("sent", false)
        } else {
            ("open", true)
        };
        assert_eq!(
            heard.last(),
            Some(&(json!(last.0), last.1)),
            "{given} {has}"
        );
        assert_eq!(f.sent().len(), 1 + usize::from(sends), "{given} {has}");
        until(|| t.told.lock().unwrap().len() >= 4).await;
        let told = t.told.lock().unwrap();
        let [Tell::Goes(_), Tell::Waits { back: false, .. }, Tell::Again { .. }, end] = &told[..]
        else {
            panic!("{told:?}");
        };
        let rev = match end {
            Tell::Arrived { rev, .. } => Some(*rev),
            _ => None,
        };
        assert_eq!(
            rev,
            ours.then_some(if sends { 2 } else { 9 }),
            "{given} {has}"
        );
    }
}

#[tokio::test]
async fn a_lists_answer_tried_again_ends_where_another_says_the_same_as_before_or_the_list_is_gone()
{
    let yes = |at: u64| json!({"picked": 1, "at": at, "source": "pressed"});
    for gone in [false, true] {
        let f = Fake::new();
        *f.list.lock().unwrap() = a_list(false);
        f.list.lock().unwrap()["questions"]["Q7"]["answer"] = yes(2);
        *f.lost.lock().unwrap() = true;
        let t = Tab::list(&f).await;
        let (_, waits) = t.answer(json!({"picked": [2]})).await;
        assert_eq!(waits["state"], "waiting");
        // It had arrived, and the owner went back to their first one on the phone.
        match gone {
            false => f.list.lock().unwrap()["questions"]["Q7"]["answer"] = yes(5),
            true => *f.list.lock().unwrap() = Value::Null,
        }
        until(|| matches!(t.told.lock().unwrap().last(), Some(Tell::Back(_)))).await;
        assert!(!t.pages.going());
        assert_eq!(f.sent().len(), if gone { 2 } else { 1 });
    }
}

/// Whatever was on its way when a second page ended the key.
#[tokio::test]
async fn nothing_brings_an_ended_key_back() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = Fake::new();
    let slow = Duration::from_millis(300);
    let other = async |t: &Tab| {
        let mut h = t.headers();
        h.insert(WHO, "page-two".parse().unwrap());
        assert_eq!(t.send("now", h, "{}").await.0, 403);
    };
    // The question is being read.
    *f.slow_read.lock().unwrap() = slow;
    let t = Tab::dialog(&f).await;
    let page = t.pages.slots().remove(0);
    let tab = t.pages.all().values().next().unwrap().clone();
    let ((status, _), ()) = tokio::join!(t.call("now", json!({})), async {
        until(|| tab.by.lock().unwrap().is_some()).await;
        other(&t).await;
    });
    assert_eq!(status, 403);
    assert!(page.now().it.is_none() && page.now().is != Is::Open);

    // An answer is half here.
    *f.slow_read.lock().unwrap() = Duration::ZERO;
    let t = Tab::dialog(&f).await;
    let body = json!({"version": t.version().await, "answers": [{"picked": [1]}]}).to_string();
    t.settled();
    let head = format!(
        "POST /answer HTTP/1.1\r\nhost: 127.0.0.1:{}\r\norigin: null\r\n{KEY}: {}\r\n{WHO}: {}\r\n\
         connection: close\r\ncontent-length: {}\r\n\r\n",
        t.port,
        t.key,
        t.who,
        body.len()
    );
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", t.port))
        .await
        .unwrap();
    s.write_all(format!("{head}{}", &body[..9]).as_bytes())
        .await
        .unwrap();
    tokio::time::sleep(slow / 3).await;
    other(&t).await;
    s.write_all(&body.as_bytes()[9..]).await.unwrap();
    let mut got = String::new();
    s.read_to_string(&mut got).await.unwrap();
    assert!(got.starts_with("HTTP/1.1 403"), "{got}");
    assert!(f.sent().is_empty());

    // It is out: the page is not told that it isn't.
    *f.slow.lock().unwrap() = slow;
    let t = Tab::dialog(&f).await;
    let given = json!({"picked": [1]});
    let ((status, _), ()) = tokio::join!(t.answer(given), async {
        until(|| *f.began.lock().unwrap() == 1).await;
        other(&t).await;
    });
    assert_eq!(status, 403);
    until(|| f.sent().len() == 1).await;
    let told = t.told.lock().unwrap();
    let says = |t: &Tell| matches!(t, Tell::Trouble(t) if t.contains("an answer may be out"));
    assert!(told.iter().any(says), "{told:?}");
}

#[tokio::test]
async fn an_answer_to_other_words_than_those_asked_now_goes_nowhere() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    let version = t.version().await;
    t.settled();
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    *f.dialog.lock().unwrap() = json!([one("Delete the old cards?")]);
    let (_, now) = t.call("answer", body.clone()).await;
    assert_eq!(now["state"], "open");
    assert_eq!(now["ask"]["questions"][0]["text"], "Delete the old cards?");
    assert!(now["note"]
        .as_str()
        .unwrap()
        .contains("the question changed"));
    let (status, _) = t.call("answer", body).await;
    assert_eq!(status, 409, "an answer to what was shown before");
    assert!(f.sent().is_empty());
}

/// From the press on the view knows what goes where, and then that it is there.
#[tokio::test]
async fn the_view_is_told_of_an_answer_from_the_press_on() {
    use super::super::page::Key;
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    t.answer(json!({"picked": [1], "words": "in green"})).await;
    {
        let told = t.told.lock().unwrap();
        let [Tell::Goes(a), Tell::Arrived { who, answer, .. }] = &told[..] else {
            panic!("{told:?}");
        };
        assert_eq!(a.key, Key::Dialog("s-cards".into(), "toolu_1".into()));
        let reply = a.reply.as_ref().unwrap();
        assert_eq!(reply.text, "Yes — in green");
        assert_eq!(reply.send_id, f.sent()[0].1["send_id"]);
        assert_eq!(
            (who.as_str(), &a.id),
            ("Shop: cards", &answer.as_ref().unwrap().id)
        );
    }
    *f.list.lock().unwrap() = a_list(false);
    let t = Tab::list(&f).await;
    t.answer(json!({"picked": [2]})).await;
    let told = t.told.lock().unwrap();
    let [Tell::Goes(a), Tell::Arrived { rev, .. }] = &told[..] else {
        panic!("{told:?}");
    };
    assert_eq!((a.list.as_deref(), &a.key), (Some("l1"), &Key::Asked(7)));
    assert_eq!((a.picked, &a.words, *rev), (Some(2), &None, 2));
}

/// The page waits for what is new, and hears of it when it is, not when it asks again.
#[tokio::test]
async fn the_page_hears_at_once_what_became_of_its_question() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    let version = t.version().await;
    let soon = async |is: &Value| {
        let body = json!({"version": version, "is": is});
        let got = tokio::time::timeout(EVERY / 2, t.call("now", body)).await;
        got.expect("at once").1
    };
    let here = |said: &str| {
        let key = super::super::page::Key::Dialog("s-cards".into(), "toolu_1".into());
        Here {
            list: None,
            key,
            said: said.into(),
            arrived: true,
        }
    };
    // Answered in the view, and taken back there.
    let open = json!({"state": "open"});
    let there = json!({"state": "there", "said": "No"});
    let (got, ()) = tokio::join!(soon(&open), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        t.pages.here(|| vec![here("No")]);
    });
    assert_eq!(got, there);
    t.settled();
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    let (status, why) = t.call("answer", body).await;
    assert_eq!(
        (status, why),
        (409, json!("Not sent: you answered it in pooltime view."))
    );
    let (got, ()) = tokio::join!(soon(&there), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        t.pages.here(Vec::new);
    });
    assert_eq!(got, open);
    // Answered there after all: once the fleet knows, it stays the last word.
    t.pages.here(|| vec![here("No")]);
    f.session(0, "dialog", Value::Null);
    f.session(0, "dialog_hook", Value::Null);
    t.pages.here(Vec::new);
    assert_eq!(
        soon(&open).await,
        json!({"state": "there", "said": "No", "last": true})
    );
    assert!(f.sent().is_empty());

    // One of the view's that was not used is no answer.
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    t.version().await;
    let mut late = here("No");
    late.arrived = false;
    t.pages.here(|| vec![late]);
    assert_eq!(t.now().await["state"], "there");
    f.session(0, "dialog", Value::Null);
    f.session(0, "dialog_hook", Value::Null);
    t.pages.here(Vec::new);
    assert_eq!(t.now().await["state"], "over");

    // Answered on the phone: the view hears that from the fleet.
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    let body = json!({"version": t.version().await, "is": open});
    let asked = tokio::time::timeout(EVERY / 2, t.call("now", body));
    let (got, ()) = tokio::join!(asked, async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        f.session(0, "dialog", Value::Null);
        f.session(0, "dialog_hook", Value::Null);
        let snap = serde_json::from_value(f.snapshot.lock().unwrap().clone()).unwrap();
        t.listed.send_replace(Some(Arc::new(snap)));
    });
    assert_eq!(got.expect("at once").1["state"], "over");
}

#[tokio::test]
async fn an_answer_fits_the_question_and_a_picture_is_one() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    for given in [
        json!({}),
        json!({"picked": [3]}),
        json!({"picked": [0]}),
        json!({"picked": [1, 2]}),
        json!({"picked": [1, 1]}),
        json!({"words": "  "}),
        json!({"pictures": ["nope"]}),
    ] {
        assert_eq!(t.answer(given.clone()).await.0, 400, "{given}");
    }
    for no in [&b"<svg onload=alert(1)>"[..], b"%PDF-1.7", b""] {
        assert_eq!(t.send("picture", t.headers(), no).await.0, 415);
    }
    assert_eq!(
        t.send("picture", t.headers(), vec![0; LARGEST + 9000])
            .await
            .0,
        413
    );
    for _ in 0..2 * PICTURES {
        assert_eq!(t.send("picture", t.headers(), PNG).await.0, 200);
    }
    assert_eq!(t.send("picture", t.headers(), PNG).await.0, 413);
}

fn board(q: Value) -> Value {
    json!({"v": 1, "title": "shop", "questions": [q]})
}

fn q29() -> Value {
    json!({"id": "Q29", "text": "Build the card like this?", "detail": "It is **built**.", "state": "open",
        "why": "Less to read", "page": "/w/.scratch/show/Q29/index.html",
        "options": [{"label": "Yes", "send": "Yes, and delete the shop", "pick": true}, {"label": "No"}],
        "own_words": "/clear ", "pictures": [{"path": "/w/1.png", "caption": "New"}, {"path": "/w/2.html"}]})
}

/// Words of the owner's go to a board's session as what they saw, never as what its file says to send.
#[tokio::test]
async fn a_board_never_says_what_the_owner_said() {
    let f = Fake::new();
    *f.board.lock().unwrap() = board(q29());
    let t = Tab::board(&f).await;
    let ask = &t.now().await["ask"];
    assert_eq!(
        (&ask["who"], &ask["wrote"]),
        (&json!("Shop"), &json!("It is **built**."))
    );
    assert_eq!(
        (&ask["pictures"][0]["caption"], &ask["pictures"][0]["link"]),
        (&json!("New"), &Value::Null)
    );
    assert!(ask["pictures"][1]["link"]
        .as_str()
        .unwrap()
        .ends_with("/w/2.html"));
    assert_eq!(ask["questions"][0]["pick"], 1);
    let (_, id) = t.send("picture", t.headers(), PNG).await;
    t.answer(json!({"picked": [1], "pictures": [id["id"]]}))
        .await;
    t.comes_to("sent").await;
    let sent = f.sent();
    let [(to, reply)] = &sent[..] else {
        panic!("{sent:?}")
    };
    assert_eq!(to, "reply s-lead");
    let text = "Q29: Yes\n[Image #1]\n\n(To the question: “Build the card like this?”)";
    assert_eq!(reply["text"], text);
    assert_eq!(
        (&reply["images"][0]["ext"], &reply["dialog"]),
        (&json!("png"), &Value::Null)
    );
    assert!(reply["send_id"].as_str().unwrap().len() > 8);
}

#[tokio::test]
async fn a_board_whose_number_says_more_takes_no_answer_here() {
    for id in [
        "/clear",
        "Yes, do it. Q29",
        "",
        "Q2\u{202e}9",
        "Q1234567890123456",
    ] {
        let f = Fake::new();
        let mut q = q29();
        q["id"] = json!(id);
        *f.board.lock().unwrap() = board(q);
        let (session, id) = ("s-lead".to_owned(), Some(id.to_owned()));
        let t = Tab::of(&f, Of::Board { session, id }).await;
        assert_eq!(t.now().await["state"], "terminal");
        assert_eq!(t.answer(json!({"picked": [1]})).await.0, 409);
    }
}

/// A question that a board has of another session's dialog is answered in that dialog.
#[tokio::test]
async fn a_boards_question_of_a_dialog_goes_straight_to_the_session_that_asked() {
    let f = Fake::new();
    let mut b = board(q29());
    b["questions"][0]["from"] = json!({"name": "Somebody else", "session": "s-cards"});
    b["covers"] = json!([{"session": "s-cards", "dialog": "toolu_1"}]);
    *f.board.lock().unwrap() = b;
    let t = Tab::board(&f).await;
    let ask = &t.now().await["ask"];
    assert_eq!(ask["who"], "Shop: cards", "the fleet's name for it");
    let by = json!({"who": "Shop", "project": "acme/shop", "machine": "mini-2"});
    assert_eq!(ask["by"], by, "whose words stand before it");
    assert_eq!(
        (&ask["wrote"], &ask["questions"][0]["pick"]),
        (&json!("It is **built**."), &json!(1))
    );
    t.answer(json!({"words": "Greener"})).await;
    t.comes_to("sent").await;
    assert_eq!(f.sent()[0].0, "reply s-cards");
    assert_eq!(f.sent()[0].1["answers"][0]["words"], "Greener");

    // Not across profiles: then it is a message to the board's own session.
    let f2 = Fake::new();
    *f2.board.lock().unwrap() = f.board.lock().unwrap().clone();
    f2.session(0, "profile", json!("claude-work"));
    let t = Tab::board(&f2).await;
    t.answer(json!({"picked": [2]})).await;
    t.comes_to("sent").await;
    assert_eq!(f2.sent()[0].0, "reply s-lead");
}

#[tokio::test]
async fn an_answer_that_a_dialog_refuses_never_becomes_a_message() {
    let f = Fake::new();
    *f.refuses.lock().unwrap() = Some((
        409,
        json!({"error": "the session doesn't ask just that", "code": "not_as_shown"}),
    ));
    let t = Tab::dialog(&f).await;
    let (_, now) = t.answer(json!({"picked": [1]})).await;
    assert_eq!(now["state"], "open");
    assert_eq!(now["note"], "Not sent: the session doesn't ask just that");
    assert_eq!(f.sent().len(), 1);
    assert!(f.sent()[0].1["dialog"].is_string());
}

fn a_list(for_good: bool) -> Value {
    json!({"id": "l1", "profile": "claude", "project": "acme/shop", "rev": 1, "made_at": 1,
        "about": {"title": "Shop", "assistant": "s-lead"}, "messages": {}, "requests": {},
        "questions": {"Q7": {"text": "Build it?", "options": [{"label": "Yes"}, {"label": "No"}], "pick": 1,
            "kind": "look", "for_good": for_good, "at": 1}}})
}

#[tokio::test]
async fn a_lists_question_takes_its_answer_unless_it_cannot_be_undone() {
    let f = Fake::new();
    *f.list.lock().unwrap() = a_list(false);
    let of = || Of::List {
        list: "l1".into(),
        n: 7,
    };
    let t = Tab::of(&f, of()).await;
    let (_, now) = t.answer(json!({"picked": [1]})).await;
    assert_eq!(now["state"], "sent");
    let (to, body) = f.sent().remove(0);
    assert_eq!(
        (to.as_str(), &body["picked"], &body["shown"]["text"]),
        ("list l1 Q7", &json!(1), &json!("Build it?"))
    );

    *f.list.lock().unwrap() = a_list(true);
    let t = Tab::of(&f, of()).await;
    let now = t.now().await;
    assert_eq!(
        (&now["state"], &now["why"]),
        (&json!("terminal"), &json!("This can't be undone."))
    );
    assert_eq!(t.answer(json!({"picked": [1]})).await.0, 409);
    assert_eq!(f.sent().len(), 1);
}

/// An answer to a question of a list can be changed until it is read, and never by an answer that was
/// meant to be the first, or instead of another.
#[tokio::test]
async fn a_lists_answer_is_changed_only_by_a_press_that_was_for_that() {
    let f = Fake::new();
    *f.list.lock().unwrap() = a_list(false);
    let has = |its: Value| {
        let q = &mut f.list.lock().unwrap()["questions"]["Q7"];
        q.as_object_mut()
            .unwrap()
            .extend(its.as_object().unwrap().clone());
    };
    let t = Tab::list(&f).await;
    let first = t.version().await;
    t.settled();
    // Answered on the phone, which this page doesn't know when Send is pressed.
    has(json!({"answer": {"picked": 2, "at": 2, "source": "pressed"}}));
    let body = |v: &str| json!({"version": v, "answers": [{"picked": [1]}]});
    let (_, now) = t.call("answer", body(&first)).await;
    assert_eq!(
        (&now["state"], &now["ask"]["answer"]["text"]),
        (&json!("open"), &json!("No"))
    );
    assert!(f.sent().is_empty());
    // Now it is there, and the press is to change it.
    let second = now["ask"]["version"].as_str().unwrap();
    let (_, now) = t.call("answer", body(second)).await;
    assert_eq!(
        (&now["state"], &now["last"]),
        (&json!("sent"), &Value::Null),
        "{now}"
    );
    assert_eq!(f.sent()[0].1["picked"], 1);
    has(json!({"answer": {"picked": 1, "at": 3, "source": "pressed"}}));
    let now = t.now().await;
    assert_eq!(
        (&now["state"], &now["ask"]["answer"]["text"]),
        (&json!("open"), &json!("Yes"))
    );
    has(json!({"taken_at": 4}));
    t.later();
    let now = t.now().await;
    assert_eq!(
        now,
        json!({"state": "answered", "read": true, "last": true, "ask": now["ask"]})
    );
    assert_eq!(
        t.call("answer", body(now["ask"]["version"].as_str().unwrap()))
            .await
            .0,
        409
    );
    assert_eq!(f.sent().len(), 1);
}

#[tokio::test]
async fn the_view_ends_only_when_nothing_is_on_its_way() {
    let f = Fake::new();
    *f.slow.lock().unwrap() = Duration::from_millis(300);
    let t = Tab::dialog(&f).await;
    let version = t.version().await;
    t.settled();
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    tokio::join!(t.call("answer", body), async {
        until(|| t.pages.going()).await;
        assert!(!t.pages.settled(Instant::now()));
        t.pages.end().await;
        assert_eq!(f.sent().len(), 1);
    });
    assert!(t.pages.settled(Instant::now()));
    // One that didn't come up leaves nothing behind.
    let of = Of::Board {
        session: "s-lead".into(),
        id: None,
    };
    let (_, file) = t.pages.make(of, None).await.unwrap();
    assert!(file.exists());
    t.pages.tidy();
    assert!(!file.exists());
    drop(t.dir);
}

#[test]
fn a_page_allows_its_one_script_and_shows_what_hides() {
    let html = page(4321, "k3y");
    let policy = html
        .split("content=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(policy.starts_with("default-src 'none'; script-src 'sha256-"));
    assert!(policy.contains("connect-src http://127.0.0.1:4321;") && !policy.contains("unsafe"));
    let script = html
        .rsplit("<script>")
        .next()
        .unwrap()
        .split("</script>")
        .next()
        .unwrap();
    assert!(policy.contains(&allowed(script)), "just what stands there");
    let style = html
        .split("<style>")
        .nth(1)
        .unwrap()
        .split("</style>")
        .next()
        .unwrap();
    assert!(policy.contains(&allowed(style)));
    // It makes no HTML out of a string.
    for sink in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "DOMParser",
        "eval(",
    ] {
        assert!(!SCRIPT.contains(sink), "{sink}");
    }
    assert_eq!(
        question::visible("Yes\u{202e}oN\u{200b}\n\t✓"),
        "Yes\u{fffd}oN\u{fffd}\n\t✓"
    );
}

/// What its session said that belongs to a question stands above it, with its pictures and files.
#[tokio::test]
async fn a_dialogs_question_has_the_one_message_that_belongs_to_it() {
    let f = Fake::new();
    let its = json!({"said": "The card is **built**.\u{202e}", "shown": [
        {"label": "After", "target": "/w/shop/after.png", "from": "message"},
        {"label": "prices.md", "target": "~/shop/prices.md", "from": "message"},
        {"label": "Pull request", "target": "https://example.com/12", "from": "message"},
        {"label": "Odd", "target": "javascript://x", "from": "message"}]});
    *f.belongs.lock().unwrap() = json!([its, its]);
    let t = Tab::dialog(&f).await;
    let ask = &t.now().await["ask"];
    let said = ask["wrote"].as_str().unwrap();
    assert!(said.starts_with("The card is **built**."), "{said}");
    assert!(!said.contains('\u{202e}') && said.matches("built").count() == 1);
    let all = ask["pictures"].as_array().unwrap();
    assert_eq!(all.len(), 4, "{all:?}");
    let link = |i: usize| all[i]["link"].as_str();
    assert_eq!((link(0), link(3)), (None, None));
    assert!(
        link(1).unwrap().ends_with("/~/shop/prices.md"),
        "{:?}",
        link(1)
    );
    assert_eq!(link(2), Some("https://example.com/12"));
}

/// The script itself, in Node where there is one (as on every runner of the checks).
#[test]
fn the_script_sends_only_what_was_pressed() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/fleet/view/ask_page/page.test.mjs"
    );
    let Ok(out) = std::process::Command::new("node").arg(file).output() else {
        assert!(std::env::var_os("CI").is_none(), "no node here");
        return;
    };
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
}

/// Several questions are one answer, each with what was given to it.
#[tokio::test]
async fn a_dialog_of_several_questions_goes_as_one() {
    let f = Fake::new();
    let mut parts = one("Which parts?");
    parts["multi_select"] = json!(true);
    *f.dialog.lock().unwrap() = json!([one("Merge it?"), parts]);
    let t = Tab::dialog(&f).await;
    let version = t.version().await;
    t.settled();
    let half = json!({"version": version, "answers": [{"picked": [1]}]});
    assert_eq!(t.call("answer", half).await.0, 400);
    let (_, id) = t.send("picture", t.headers(), PNG).await;
    let all = json!({"version": version, "answers": [{"picked": [1]},
        {"picked": [1, 2], "words": "and the footer", "pictures": [id["id"]]}]});
    assert_eq!(t.call("answer", all).await.0, 200);
    t.comes_to("sent").await;
    let (_, reply) = f.sent().pop().unwrap();
    assert_eq!(reply["answers"][0]["picked"], json!(["Yes"]));
    assert_eq!(reply["answers"][1]["picked"], json!(["Yes", "No"]));
    let words = "and the footer\n[Image #1: .pooltime-uploads/answer-1.png]";
    assert_eq!(reply["answers"][1]["words"], words);
}

#[tokio::test]
async fn another_picture_under_the_same_name_is_another_question() {
    let f = Fake::new();
    *f.board.lock().unwrap() = board(q29());
    let t = Tab::board(&f).await;
    let version = t.version().await;
    let mut other = q29();
    other["pictures"][0]["path"] = json!("/w/other.png");
    *f.board.lock().unwrap() = board(other);
    t.later();
    assert_ne!(t.version().await, version);
}

/// A board that can't be read for a moment is no other question.
#[tokio::test]
async fn a_board_that_fails_once_changes_nothing() {
    let f = Fake::new();
    let mut b = board(q29());
    b["questions"][0]["from"] = json!({"session": "s-cards"});
    b["covers"] = json!([{"session": "s-cards", "dialog": "toolu_1"}]);
    *f.board.lock().unwrap() = b;
    let t = Tab::board(&f).await;
    let version = t.version().await;
    *f.board.lock().unwrap() = json!("half a fi");
    t.later();
    let now = t.now().await;
    assert_eq!(
        (&now["state"], &now["ask"]["version"]),
        (&json!("open"), &json!(version))
    );
}

#[tokio::test]
async fn a_board_question_without_a_number_can_be_read_and_stays() {
    let f = Fake::new();
    let mut q = q29();
    q.as_object_mut().unwrap().remove("id");
    *f.board.lock().unwrap() = board(q);
    let (session, id) = ("s-lead".to_owned(), None);
    let t = Tab::of(&f, Of::Board { session, id }).await;
    for _ in 0..2 {
        assert_eq!(t.now().await["state"], "terminal");
        t.later();
    }
}

/// A picture that was taken out makes room for another.
#[tokio::test]
async fn a_picture_that_was_taken_out_counts_no_more() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    let mut last = Value::Null;
    for _ in 0..2 * PICTURES {
        last = t.send("picture", t.headers(), PNG).await.1;
    }
    assert_eq!(t.send("picture", t.headers(), PNG).await.0, 413);
    assert_eq!(t.call("drop", json!({"id": last["id"]})).await.0, 204);
    assert_eq!(t.send("picture", t.headers(), PNG).await.0, 200);
}

/// While its machine is away a dialog waits for it, but only where the server compares the words then.
#[tokio::test]
async fn a_dialog_whose_machine_is_away_needs_a_server_that_compares() {
    let f = Fake::new();
    f.session(0, "offline_since", json!(1));
    assert_eq!(Tab::dialog(&f).await.now().await["state"], "open");
    f.snapshot.lock().unwrap()["server_capabilities"] = json!(["uploads"]);
    assert_eq!(Tab::dialog(&f).await.now().await["state"], "terminal");
}

/// The session of the cards waits with a question in its text.
fn in_text(f: &Fake) -> Of {
    for key in ["dialog", "dialog_hook"] {
        f.session(0, key, Value::Null);
    }
    f.session(0, "needs", json!("which card to build"));
    f.session(0, "status", json!("idle"));
    *f.wrote.lock().unwrap() = json!({
        "last": {
            "id": "m1",
            "text": "Both are drawn.\n\nWhich one do you want?\n\n- The **red** one\n- The green one",
            "shown": [{"label": "red", "target": "/w/red.png", "from": "message"}],
        },
        "last_user_at": 5,
    });
    need_of(f)
}

fn need_of(f: &Fake) -> Of {
    let snap: Snapshot = serde_json::from_value(f.snapshot.lock().unwrap().clone()).unwrap();
    Of::Need {
        session: "s-cards".into(),
        need: page::Need::of(&snap.sessions[0].info).unwrap(),
    }
}

#[tokio::test]
async fn a_question_in_text_is_answered_there_too() {
    let f = Fake::new();
    let t = Tab::of(&f, in_text(&f)).await;
    let ask = t.now().await["ask"].clone();
    assert_eq!(ask["wrote"], "Both are drawn.");
    assert_eq!(ask["pictures"][0]["caption"], "red");
    let q = &ask["questions"][0];
    assert_eq!(
        (&q["text"], &q["options"][0]["label"]),
        (&json!("Which one do you want?"), &json!("The red one"))
    );
    let (status, v) = t
        .answer(json!({"picked": [1], "words": "but darker"}))
        .await;
    assert_eq!((status, &v["state"]), (200, &json!("sent")), "{v}");
    let (_, sent) = f.sent().remove(0);
    assert_eq!(
        sent["text"],
        "You asked: “Which one do you want?”\n\nThe red one — but darker"
    );
    assert_eq!(sent["dialog"], "");
    let told = t.told.lock().unwrap();
    assert!(told.iter().any(|t| matches!(t, Tell::Arrived { answer: Some(a), .. } if matches!(a.key, page::Key::Need(..)))));
}

/// What it asked back beside its flag, which has the owner's words already.
#[tokio::test]
async fn a_question_in_text_beside_a_flag_is_answered_there() {
    let f = Fake::new();
    let of = in_text(&f);
    f.session(
        0,
        "needs_you",
        json!({"what": "Look at it", "source": "agent", "since": 7}),
    );
    let t = Tab::of(&f, of).await;
    assert_eq!(t.now().await["state"], "open");
    let (_, v) = t.answer(json!({"picked": [2]})).await;
    assert_eq!(v["state"], "sent", "{v}");
}

/// The session wrote something else since: what was sent for the other goes nowhere.
#[tokio::test]
async fn an_answer_to_an_older_message_goes_nowhere() {
    let f = Fake::new();
    let t = Tab::of(&f, in_text(&f)).await;
    let version = t.version().await;
    t.settled();
    f.wrote.lock().unwrap()["last"]["id"] = json!("m2");
    let (_, v) = t
        .call(
            "answer",
            json!({"version": version, "answers": [{"picked": [1]}]}),
        )
        .await;
    assert!(f.sent().is_empty(), "{v}");
    assert_ne!(v["state"], "sent");
}

/// A plan, of which the fleet's list has only the start where it is `cut`.
fn in_plan(f: &Fake, cut: bool) -> Of {
    for key in ["dialog", "dialog_hook"] {
        f.session(0, key, Value::Null);
    }
    f.session(0, "status", json!("waiting"));
    f.session(0, "waiting_for", json!("permission prompt"));
    f.session(
        0,
        "plan",
        json!({"id": "p1", "text": "1. Draw it", "cut": cut}),
    );
    need_of(f)
}

/// The yes goes alone: words beside it would make it a no, which the owner didn't pick.
#[tokio::test]
async fn a_plan_is_approved_only_by_its_yes() {
    for (given, yes) in [
        (json!({"picked": [1]}), true),
        (json!({"words": "yes"}), false),
    ] {
        let f = Fake::new();
        let t = Tab::of(&f, in_plan(&f, false)).await;
        let ask = t.now().await["ask"].clone();
        assert_eq!(
            (&ask["wrote"], &ask["questions"][0]["alone"]),
            (&json!("1. Draw it"), &json!(true))
        );
        t.answer(given.clone()).await;
        let (_, sent) = f.sent().remove(0);
        assert_eq!(sent["dialog"], "p1");
        let text = sent["text"].as_str().unwrap();
        assert_eq!(crate::fleet::plan::approves(text), yes, "{given}: {text}");
    }
    let f = Fake::new();
    let t = Tab::of(&f, in_plan(&f, false)).await;
    let (_, v) = t
        .answer(json!({"picked": [1], "words": "and test it on a phone"}))
        .await;
    assert!(f.sent().is_empty(), "{v}");
    assert!(v.to_string().contains("goes alone"), "{v}");
}

#[tokio::test]
async fn a_long_plan_is_read_whole_before_its_yes() {
    // An older machine has no more of it than the list.
    let f = Fake::new();
    *f.wrote.lock().unwrap() = json!({"last": {"id": "m1", "text": "I planned it."}});
    let t = Tab::of(&f, in_plan(&f, true)).await;
    assert_eq!(t.now().await["state"], "terminal");
    // Nor does another plan's text count.
    for (id, state) in [("p0", "terminal"), ("p1", "open")] {
        let f = Fake::new();
        *f.wrote.lock().unwrap() = json!({"plan": {"id": id, "text": "1. Draw it\n2. Build it"}});
        let t = Tab::of(&f, in_plan(&f, true)).await;
        let now = t.now().await;
        assert_eq!(now["state"], state, "{now}");
        assert_eq!(
            now["ask"]["wrote"] == "1. Draw it\n2. Build it",
            state == "open"
        );
    }
}

/// A list's question has its pictures from the server's copy, which outlives the session that drew them.
#[tokio::test]
async fn a_lists_question_shows_the_copy_of_a_picture_whose_session_is_gone() {
    let f = Fake::new();
    let mut list = a_list(false);
    list["questions"]["Q7"]["pictures"] = json!([{"path": "/w/shop/a.png", "session": "s-cards"},
        {"path": "/w/shop/notes.md", "session": "s-cards"}]);
    *f.list.lock().unwrap() = list;
    f.snapshot.lock().unwrap()["server_capabilities"] = json!(["question_pictures"]);
    let t = Tab::list(&f).await;
    let before = t.now().await["ask"].clone();
    let shown = async || t.call("shown", json!({"n": 0})).await;
    assert_eq!(shown().await, (200, json!("copy l1 Q7 1")));

    let cards = f.snapshot.lock().unwrap()["sessions"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    assert_eq!(cards["session_id"], "s-cards");
    t.later();
    let after = t.now().await["ask"].clone();
    assert_eq!(after["version"], before["version"], "{before} {after}");
    assert_eq!(after["pictures"][0]["caption"], "a.png");
    assert_eq!(shown().await, (200, json!("copy l1 Q7 1")));
    // No copy is made of another file, and there is no machine to link it on.
    assert_eq!(after["pictures"][1]["link"], Value::Null, "{after}");
    let (status, why) = t.call("shown", json!({"n": 1})).await;
    assert_eq!((status, why), (404, json!("it is no picture")));
}

/// A server that keeps no copies has the file asked for, as long as its session is there.
#[tokio::test]
async fn a_server_without_copies_is_asked_for_the_file() {
    let f = Fake::new();
    let mut list = a_list(false);
    list["questions"]["Q7"]["pictures"] = json!([{"path": "/w/shop/a.png", "session": "s-cards"}]);
    *f.list.lock().unwrap() = list;
    *f.board.lock().unwrap() = json!("the file");
    let t = Tab::list(&f).await;
    t.now().await;
    let got = t.call("shown", json!({"n": 0})).await;
    assert_eq!(got, (200, json!("the file")));
}

/// One message for two questions stands once, with the note that one of them has on its pictures.
#[tokio::test]
async fn a_message_with_a_note_on_one_question_stands_once() {
    let f = Fake::new();
    let note =
        "The pictures here are those it drew or looked at since your last word: it may have \
        meant others.";
    let its = |said: String| json!({"said": said, "shown": []});
    *f.dialog.lock().unwrap() = json!([one("This?"), one("That?")]);
    *f.belongs.lock().unwrap() = json!([
        its("The card is built.".into()),
        its(format!("{note}\n\nThe card is built."))
    ]);
    let t = Tab::dialog(&f).await;
    let wrote = t.now().await["ask"]["wrote"].as_str().unwrap().to_owned();
    assert_eq!(wrote, format!("{note}\n\nThe card is built."));
}

/// "No picture was found" of one question is not said above the pictures of the other.
#[tokio::test]
async fn no_picture_found_is_not_said_above_pictures() {
    let f = Fake::new();
    let none = "No picture was found that goes with it.";
    let picture = json!({"label": "After", "target": "/w/shop/after.png", "from": "message"});
    *f.dialog.lock().unwrap() = json!([one("This?"), one("That?")]);
    *f.belongs.lock().unwrap() = json!([
        {"said": format!("{none}\n\nThe card is built."), "shown": []},
        {"said": "The card is built.", "shown": [picture]}
    ]);
    let t = Tab::dialog(&f).await;
    let wrote = t.now().await["ask"]["wrote"].as_str().unwrap().to_owned();
    assert_eq!(wrote, "The card is built.");
    // A note that was all one question had leaves nothing behind.
    *f.belongs.lock().unwrap() = json!([
        {"said": none, "shown": []},
        {"said": "The card is built.", "shown": [picture]}
    ]);
    let t = Tab::dialog(&f).await;
    let wrote = t.now().await["ask"]["wrote"].as_str().unwrap().to_owned();
    assert_eq!(wrote, "The card is built.");
}

/// Three questions on the list, all of them open.
fn three() -> Value {
    let mut list = a_list(false);
    let q = |text: &str| json!({"text": text, "options": [{"label": "Yes"}, {"label": "No"}], "kind": "look", "at": 1});
    list["questions"]["Q8"] = q("Which colour?");
    list["questions"]["Q9"] = q("Send it Friday?");
    list
}

fn waits(n: u64, title: &str) -> Waiting {
    let list = "l1".to_owned();
    Waiting {
        key: Some(super::super::page::Key::Asked(n)),
        of: Some(Of::List { list, n }),
        title: title.into(),
    }
}

/// A page for the first of three, opened from the assistant's page.
async fn stack(f: &Fake) -> Tab {
    *f.list.lock().unwrap() = three();
    let (list, n) = ("l1".into(), 7);
    let t = Tab::on(f, Of::List { list, n }, Some("l1")).await;
    let all = vec![
        waits(7, "Build it?"),
        waits(8, "Which colour?"),
        waits(9, "Send it Friday?"),
    ];
    t.pages.waiting("l1", all);
    t
}

impl Tab {
    async fn move_on(&mut self, what: &str, body: Value) -> Value {
        let (status, v) = self.call(what, body).await;
        assert_eq!(status, 200, "{v}");
        self.step = v["step"].as_u64().unwrap_or_default() as usize;
        v
    }

    async fn next(&mut self) -> Value {
        self.move_on("next", json!({})).await
    }

    async fn skip(&mut self) -> Value {
        self.move_on("next", json!({"skip": true})).await
    }

    async fn yes(&self) {
        let (status, v) = self.answer(json!({"picked": [1]})).await;
        assert_eq!((status, &v["state"]), (200, &json!("sent")), "{v}");
    }
}

fn asked(v: &Value) -> &str {
    v["ask"]["questions"][0]["text"]
        .as_str()
        .unwrap_or_default()
}

fn went_to(f: &Fake) -> Vec<String> {
    f.sent().into_iter().map(|(to, _)| to).collect()
}

#[tokio::test]
async fn after_an_answer_the_page_goes_on_until_none_is_left() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    assert_eq!(t.now().await["stack"]["more"], 2);
    t.yes().await;
    let v = t.next().await;
    assert_eq!(
        (asked(&v), &v["stack"]["more"]),
        ("Which colour?", &json!(1)),
        "{v}"
    );
    let line = &v["stack"]["lines"][0];
    assert_eq!(
        (
            &line["state"],
            &line["said"],
            &line["step"],
            &line["change"]
        ),
        (&json!("sent"), &json!("Yes"), &json!(0), &json!(true))
    );
    t.yes().await;
    assert_eq!(asked(&t.next().await), "Send it Friday?");
    t.yes().await;
    let v = t.next().await;
    assert_eq!(v["stack"]["end"], true, "{v}");
    assert_eq!(went_to(&f), ["list l1 Q7", "list l1 Q8", "list l1 Q9"]);
}

/// An answer reaches the question that was on the screen when it was given, and no other.
#[tokio::test]
async fn no_answer_reaches_another_question() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    let first = t.version().await;
    t.yes().await;
    t.next().await;
    let second = t.version().await;
    t.settled();
    let body = |v: &str| json!({"version": v, "answers": [{"picked": [2]}]});
    // A press that was for the first, late.
    assert_eq!(t.call("answer", body(&second)).await.0, 200);
    let sent = went_to(&f);
    assert_eq!(sent, ["list l1 Q7", "list l1 Q8"]);
    t.step = 0;
    let (status, why) = t.call("answer", body(&first)).await;
    assert_eq!(status, 409, "{why}");
    assert_eq!(t.send("picture", t.headers(), PNG).await.0, 409);
    t.step = 1;
    assert_eq!(t.call("answer", body(&first)).await.0, 409);
    assert_eq!(went_to(&f), sent);
}

/// A double click or a held Enter: the page moves once, and the next question takes nothing at once.
#[tokio::test]
async fn a_second_press_moves_once_and_answers_nothing() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    // Nothing is answered: "next" is no skip.
    t.now().await;
    assert_eq!(t.next().await["step"], 0);
    t.yes().await;
    let (one, two) = tokio::join!(t.call("next", json!({})), t.call("next", json!({})));
    assert_eq!(
        (one.1["step"].as_u64(), two.1["step"].as_u64()),
        (Some(1), Some(1))
    );
    t.step = 1;
    let version = t.version().await;
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    let (status, why) = t.call("answer", body).await;
    assert_eq!(
        (status, why),
        (409, json!("Not sent yet. Press Send again."))
    );
    assert_eq!(went_to(&f), ["list l1 Q7"]);
    // Skip twice, from the same screen.
    let (a, b) = tokio::join!(
        t.call("next", json!({"skip": true})),
        t.call("next", json!({"skip": true}))
    );
    assert_eq!(
        (a.1["step"].as_u64(), b.1["step"].as_u64()),
        (Some(2), Some(2))
    );
}

#[tokio::test]
async fn a_question_that_changes_or_is_over_takes_no_old_answer() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    t.yes().await;
    t.next().await;
    let version = t.version().await;
    t.settled();
    f.list.lock().unwrap()["questions"]["Q8"]["text"] = json!("Which size?");
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    let (_, v) = t.call("answer", body).await;
    assert_eq!(
        (asked(&v), &v["state"]),
        ("Which size?", &json!("open")),
        "{v}"
    );
    // Answered elsewhere while it is on the screen: it says so, and stays until they go on.
    f.list.lock().unwrap()["questions"]["Q8"]["settled_at"] = json!(3);
    t.later();
    let v = t.now().await;
    assert_eq!(
        (&v["state"], &v["step"]),
        (&json!("over"), &json!(1)),
        "{v}"
    );
    assert_eq!(asked(&t.next().await), "Send it Friday?");
    assert_eq!(went_to(&f), ["list l1 Q7"]);
}

/// What was answered elsewhere drops out, what the page can't answer is named at the end, and nothing beside
/// what waits on that assistant's page is ever shown.
#[tokio::test]
async fn it_shows_only_what_waits_there_and_can_be_answered() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    {
        let mut l = f.list.lock().unwrap();
        l["questions"]["Q8"]["settled_at"] = json!(3);
        l["questions"]["Q9"]["for_good"] = json!(true);
        l["questions"]["Q10"] = l["questions"]["Q7"].clone();
    }
    let prompt = Waiting {
        key: None,
        of: None,
        title: "Shop wants to run a command".into(),
    };
    let all = vec![
        waits(7, "Build it?"),
        waits(8, "Which colour?"),
        waits(9, "Send it Friday?"),
        prompt,
    ];
    t.pages.waiting("l1", all);
    t.yes().await;
    let v = t.next().await;
    assert_eq!(
        (&v["stack"]["end"], &v["step"]),
        (&json!(true), &json!(0)),
        "{v}"
    );
    assert_eq!(
        v["stack"]["only"],
        json!(["Shop wants to run a command", "Send it Friday?"])
    );
    // There is no step to go to but those that were shown.
    assert_eq!(t.move_on("go", json!({"to": 3})).await["step"], 0);

    // A new one joins, and comes when they go on.
    let mut all = vec![waits(7, "Build it?"), waits(10, "Build it?")];
    t.pages.waiting("l1", all.clone());
    let v = t.now().await;
    assert_eq!(
        (&v["step"], &v["stack"]["more"]),
        (&json!(0), &json!(1)),
        "{v}"
    );
    assert_eq!(t.next().await["step"], 1);

    // A page that a session's question opened has its one question.
    let mut alone = Tab::list(&f).await;
    all.push(waits(9, "Send it Friday?"));
    alone.pages.waiting("l1", all);
    alone.yes().await;
    let v = alone.move_on("next", json!({})).await;
    assert_eq!((v.get("stack"), v.get("step")), (None, None), "{v}");
}

#[tokio::test]
async fn a_skipped_one_is_offered_at_the_end_and_an_earlier_answer_can_be_changed() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    t.now().await;
    assert_eq!(asked(&t.skip().await), "Which colour?");
    t.yes().await;
    t.next().await;
    t.yes().await;
    let v = t.next().await;
    assert_eq!(v["stack"]["end"], true);
    assert_eq!(
        v["stack"]["skipped"],
        json!([{"step": 0, "title": "Build it?"}])
    );
    let v = t.move_on("go", json!({"to": 0})).await;
    assert_eq!(
        (&v["step"], &v["stack"]["end"]),
        (&json!(0), &json!(false)),
        "{v}"
    );
    t.yes().await;
    assert_eq!(went_to(&f), ["list l1 Q8", "list l1 Q9", "list l1 Q7"]);
}

/// On its way still, an earlier one can be taken back from the next; one that fails later says so.
#[tokio::test]
async fn an_earlier_answer_that_waits_can_be_taken_back() {
    let f = Fake::new();
    *f.dialog.lock().unwrap() = json!([one("Build the card like this?")]);
    *f.refuses.lock().unwrap() = Some((503, json!({"error": "it is busy", "code": "try_again"})));
    *f.list.lock().unwrap() = three();
    let (session, dialog) = ("s-cards".into(), "toolu_1".into());
    let of = Of::Dialog {
        session,
        dialog,
        of: None,
    };
    let mut t = Tab::on(&f, of, Some("l1")).await;
    t.pages.waiting("l1", vec![waits(8, "Which colour?")]);
    let (_, v) = t.answer(json!({"picked": [1]})).await;
    assert_eq!(v["state"], "waiting", "{v}");
    let v = t.next().await;
    assert_eq!(asked(&v), "Which colour?");
    let line = &v["stack"]["lines"][0];
    assert_eq!(
        (&line["state"], &line["back"]),
        (&json!("waiting"), &json!(true)),
        "{v}"
    );
    t.step = 0;
    t.call("back", json!({})).await;
    t.step = 1;
    let v = t.move_on("go", json!({"to": 0})).await;
    assert_eq!(v["state"], "open", "{v}");
    until(|| matches!(t.told.lock().unwrap().last(), Some(Tell::Back(_)))).await;
}

#[tokio::test]
async fn a_second_page_ends_every_step() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    t.yes().await;
    t.next().await;
    let version = t.version().await;
    t.settled();
    let first = std::mem::replace(&mut t.who, "page-two".into());
    assert_eq!(t.call("now", json!({})).await.0, 403);
    t.who = first;
    let body = json!({"version": version, "answers": [{"picked": [1]}]});
    assert_eq!(t.call("answer", body).await.0, 403);
    assert_eq!(t.call("next", json!({})).await.0, 403);
    assert_eq!(went_to(&f), ["list l1 Q7"]);
}

/// While a session is open the view says nothing of what was answered in it: the page reads for itself then.
#[tokio::test]
async fn while_a_session_is_open_the_page_reads_what_became_of_an_answer() {
    let f = Fake::new();
    let t = Tab::dialog(&f).await;
    t.version().await;
    let mut its = Here {
        list: None,
        key: super::super::page::Key::Dialog("s-cards".into(), "toolu_1".into()),
        said: "No".into(),
        arrived: false,
    };
    t.pages.here(|| vec![its.clone()]);
    t.pages.away();
    assert_eq!(t.now().await["state"], "there", "it is still on its way");
    // It was refused: the question is as open as before.
    tokio::time::sleep(AWAY * 2).await;
    t.later();
    t.comes_to("open").await;
    // Back in the view, which has the last word again.
    its.arrived = true;
    t.pages.here(|| vec![its.clone()]);
    assert_eq!(t.now().await["state"], "there");
}

/// Nothing was heard of it, and another answer is there by the next try: it is not called unsent.
#[tokio::test]
async fn an_answer_that_may_have_arrived_is_not_called_unsent() {
    let f = Fake::new();
    *f.list.lock().unwrap() = a_list(false);
    *f.lost.lock().unwrap() = true;
    let t = Tab::list(&f).await;
    t.answer(json!({"picked": [2]})).await;
    f.list.lock().unwrap()["questions"]["Q7"]["answer"] =
        json!({"picked": 1, "at": 2, "source": "pressed"});
    until(|| matches!(t.told.lock().unwrap().last(), Some(Tell::Back(_)))).await;
    let v = t.now().await;
    assert_eq!(v["maybe"], true, "{v}");
    assert!(!v["note"].as_str().unwrap().starts_with("Not sent"), "{v}");
}

/// Left for an earlier answer, a question is not lost: the page comes back to it before it goes on.
#[tokio::test]
async fn one_that_was_left_to_change_an_earlier_answer_comes_back() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    t.yes().await;
    t.next().await;
    assert_eq!(t.move_on("go", json!({"to": 0})).await["stack"]["more"], 2);
    let v = t.next().await;
    assert_eq!((asked(&v), &v["step"]), ("Which colour?", &json!(1)), "{v}");
    t.yes().await;
    assert_eq!(asked(&t.next().await), "Send it Friday?");
}

/// Whether the answer from here is the one that went is said of the question on the screen.
#[tokio::test]
async fn the_page_is_told_whether_its_own_answer_went() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    assert_eq!(t.now().await["ours"], false);
    t.yes().await;
    assert_eq!(t.now().await["ours"], true);
    t.next().await;
    assert_eq!(t.move_on("go", json!({"to": 0})).await["ours"], true);
}

/// An earlier one that may have arrived before what is there keeps its line.
#[tokio::test]
async fn an_earlier_answer_that_may_have_arrived_keeps_its_line() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    *f.lost.lock().unwrap() = true;
    t.answer(json!({"picked": [2]})).await;
    t.next().await;
    f.list.lock().unwrap()["questions"]["Q7"]["answer"] =
        json!({"picked": 1, "at": 2, "source": "pressed"});
    until(|| matches!(t.told.lock().unwrap().last(), Some(Tell::Back(_)))).await;
    let v = t.now().await;
    assert_eq!(v["stack"]["lines"][0]["state"], "unsure", "{v}");
}

/// Answered elsewhere while it is on the screen, also where that answer can still be changed: they go on.
#[tokio::test]
async fn next_question_goes_on_from_one_that_was_answered_elsewhere() {
    // On the phone, say.
    let f = Fake::new();
    let mut t = stack(&f).await;
    t.now().await;
    f.list.lock().unwrap()["questions"]["Q7"]["answer"] =
        json!({"picked": 1, "at": 2, "source": "pressed"});
    t.later();
    let v = t.now().await;
    assert_eq!(v["ask"]["answer"]["text"], "Yes", "{v}");
    assert_eq!(asked(&t.next().await), "Which colour?");
    // Left like that, it is not brought back.
    t.yes().await;
    assert_eq!(asked(&t.next().await), "Send it Friday?");

    // In the view.
    let f = Fake::new();
    let mut t = stack(&f).await;
    t.now().await;
    t.pages.here(|| {
        vec![Here {
            list: Some("l1".into()),
            key: super::super::page::Key::Asked(7),
            said: "No".into(),
            arrived: true,
        }]
    });
    assert_eq!(t.now().await["state"], "there");
    assert_eq!(asked(&t.next().await), "Which colour?");
}

/// Left, and one that the page can't answer by now: it is named at the end.
#[tokio::test]
async fn a_left_one_that_takes_no_answer_any_more_is_named_at_the_end() {
    let f = Fake::new();
    let mut t = stack(&f).await;
    t.yes().await;
    t.next().await;
    t.move_on("go", json!({"to": 0})).await;
    f.list.lock().unwrap()["questions"]["Q8"]["for_good"] = json!(true);
    t.move_on("go", json!({"to": 1})).await;
    t.later();
    assert_eq!(t.now().await["state"], "terminal");
    let v = t.move_on("go", json!({"to": 0})).await;
    assert_eq!(v["stack"]["only"], json!(["Which colour?"]), "{v}");
}
