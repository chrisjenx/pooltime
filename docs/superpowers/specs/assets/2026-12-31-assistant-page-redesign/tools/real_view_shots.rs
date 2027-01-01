//! The built `pooltime view` on the page of an assistant's list that is as full as a real one, for the
//! redesign's pictures of today's page. Everything on the list went through the in-process fleet server:
//! the owner's routes (a view's token) and the assistant's `list_` tools (its machine's token).
//!
//! Not part of the build: copy it to `tests/it/redesign_shots.rs`, add `mod redesign_shots;` to
//! `tests/it/main.rs`, then
//! `REDESIGN_ONLY=140x40 REDESIGN_SHOTS=<folder> cargo test --test it redesign_shots -- --ignored --nocapture`
//! writes each screen as HTML and as text. Without `REDESIGN_ONLY` it runs 140x40, 120x30 and 80x24.

use std::path::PathBuf;
use std::time::Duration;

use pooltime::fleet::proto::{
    capability, Asked, Command, CommandResult, MachineReport, PermissionPrompt, ProfileInfo,
    PromptField, QueuedCommand, SessionInfo, SessionState, SessionStatus, PROTOCOL_VERSION,
    SESSION_HEADER, VERSION_HEADER,
};
use pooltime::fleet::server::auth::{CodeTrust, Role, JOIN_TTL};
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use super::fleet_server::{machine, start_in, Fleet};
use super::view_ends::View;

const DOWN: &[u8] = b"\x1b[B";
const UP: &[u8] = b"\x1b[A";
const PAGE_DOWN: &[u8] = b"\x1b[6~";
const PAGE_UP: &[u8] = b"\x1b[5~";
/// The wheel turned down, as a terminal says it (SGR), at column 10 of row 10.
const WHEEL_DOWN: &[u8] = b"\x1b[<65;10;10M";
const ENTER: &[u8] = b"\r";
const ESC: &[u8] = b"\x1b";
const BACKSPACE: &[u8] = b"\x7f";
const CTRL_C: &[u8] = &[0x03];

fn now_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.unwrap().as_millis() as u64
}

async fn a_moment(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// The shop's list, its owner (a view's token) and its assistant (session `a1` of the machine).
struct Shop<'a> {
    f: &'a Fleet,
    machine: String,
    owner: String,
    list: String,
    /// The highest number a request has.
    last: u64,
    sent: u32,
}

/// The numbers of the requests that a tool's answer lists (`R12 Title · …`).
fn numbers(said: &str) -> Vec<u64> {
    let one = |l: &str| l.strip_prefix('R')?.split(' ').next()?.parse().ok();
    said.lines().filter_map(one).collect()
}

impl Shop<'_> {
    /// What the tool `name` of the list says to the assistant.
    async fn tool(&mut self, name: &str, args: Value) -> String {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": args}});
        let got: Value = (self.f.client)
            .post(format!("{}/fleet/v1/fleet-mcp/claude", self.f.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .header(SESSION_HEADER, "a1")
            .bearer_auth(&self.machine)
            .json(&call)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(got["result"]["isError"], true, "{name} {call}: {got}");
        let said: String = got["result"]["content"][0]["text"].as_str().unwrap().into();
        if matches!(name, "list_sort" | "list_add") {
            self.last = numbers(&said).into_iter().chain([self.last]).max().unwrap();
        }
        said
    }

    /// The owner does something on their list: `path` under it.
    async fn owner(&self, path: &str, body: Value) -> Value {
        let at = format!("{}{path}", self.list);
        let sent = body.to_string();
        let got = self.f.req("POST", &at, Some(&self.owner), Some(body)).await;
        let code = got.status();
        let said = got.text().await.unwrap();
        assert_eq!(code, 200, "{path} {sent}: {said}");
        serde_json::from_str(&said).unwrap_or_default()
    }

    async fn read(&self) -> Value {
        let got = self.f.req("GET", &self.list, Some(&self.owner), None);
        got.await.json().await.unwrap()
    }

    /// The owner writes `text` to the assistant: the message's name.
    async fn says(&mut self, text: &str) -> String {
        self.sent += 1;
        let body = json!({"text": text, "send_id": format!("shots-{}", self.sent)});
        let got = self.owner("/messages", body).await;
        got["message"].as_str().unwrap().to_owned()
    }

    /// The owner asks for all of `wishes` in one message, each (title, their words, kind), and the
    /// assistant sorts it: the requests' numbers.
    async fn asks_for(&mut self, wishes: &[(&str, &str, &str)]) -> Vec<u64> {
        let text: Vec<&str> = wishes.iter().map(|w| w.1).collect();
        let m = self.says(&text.join(" ")).await;
        let one = |(title, words, kind): &(&str, &str, &str)| json!({"title": title, "words": words, "kind": kind});
        let requests: Vec<Value> = wishes.iter().map(one).collect();
        let said = self.tool("list_sort", json!({"message": m, "requests": requests})).await;
        numbers(&said)
    }

    /// The same for one thing with its parts, each (title, their words, kind): the whole's number and the parts'.
    async fn asks_for_parts(
        &mut self,
        whole: (&str, &str, &str),
        parts: &[(&str, &str, &str)],
    ) -> (u64, Vec<u64>) {
        let text: Vec<&str> = [whole.1].into_iter().chain(parts.iter().map(|p| p.1)).collect();
        let m = self.says(&text.join(" ")).await;
        let its = self.last + 1;
        let mut requests = vec![json!({"title": whole.0, "words": whole.1, "kind": whole.2})];
        for (title, words, kind) in parts {
            requests.push(json!({"title": title, "words": words, "kind": kind, "part_of": format!("R{its}")}));
        }
        let said = self.tool("list_sort", json!({"message": m, "requests": requests})).await;
        let all = numbers(&said);
        assert_eq!(all[0], its, "{said}");
        (its, all[1..].to_vec())
    }

    async fn set(&mut self, r: u64, mut what: Value) {
        what["request"] = json!(format!("R{r}"));
        self.tool("list_set", what).await;
    }

    async fn pass(&mut self, r: u64, stage: &str, proof: &str) {
        let args = json!({"request": format!("R{r}"), "stage": stage, "proof": proof});
        self.tool("list_pass", args).await;
    }

    /// It went live, and is closed with `note`.
    async fn close(&mut self, r: u64, proof: &str, note: &str) {
        self.pass(r, "live", proof).await;
        let args = json!({"request": format!("R{r}"), "note": note, "different": "nothing"});
        self.tool("list_close", args).await;
    }

    /// The number of the question that the assistant asks.
    async fn ask(&mut self, args: Value) -> String {
        let said = self.tool("list_ask", args).await;
        said.split(' ').next().unwrap().to_owned()
    }

    /// The owner picks option `picked` of question `q`, with all of it before them.
    async fn answers(&self, q: &str, picked: usize) {
        const ASKS: &[&str] = &[
            "text", "options", "pick", "why", "detail", "pictures", "run", "for_good", "request",
            "stage", "yes", "areas", "rule",
        ];
        let mut shown = self.read().await["questions"][q].clone();
        let all = shown.as_object_mut().unwrap();
        all.retain(|k, v| ASKS.contains(&k.as_str()) && !v.is_null());
        let body = json!({"shown": shown, "picked": picked});
        self.owner(&format!("/questions/{q}/answer"), body).await;
    }

    /// The owner's yes to change `c`, as the list has it.
    async fn says_yes(&self, c: &str) {
        const ASKS: &[&str] = &[
            "what", "why", "examples", "counted", "said", "said_in", "reading",
        ];
        let mut shown = self.read().await["changes"][c].clone();
        let all = shown.as_object_mut().unwrap();
        all.retain(|k, _| ASKS.contains(&k.as_str()));
        let body = json!({"shown": shown, "said": "yes"});
        self.owner(&format!("/changes/{c}/answer"), body).await;
    }
}

fn session(id: &str, name: &str, state: SessionState, detail: &str, hours: u64) -> SessionInfo {
    let busy = state == SessionState::Working;
    SessionInfo {
        session_id: id.into(),
        name: name.into(),
        profile: Some("claude".into()),
        project: "acme/shop".into(),
        state,
        status: Some(if busy { SessionStatus::Busy } else { SessionStatus::Waiting }),
        detail: Some(detail.into()).filter(|d: &String| !d.is_empty()),
        started_at: Some(now_ms() - hours * 3_600_000),
        created_at: Some(now_ms() - hours * 3_600_000),
        ..SessionInfo::default()
    }
}

const ASKED: &str = "How long is a login code good for?";

/// `mini` with the assistant's session and the shop's other sessions.
fn the_machine() -> MachineReport {
    let mut report = machine("mini", &["shop"], 0);
    report.profiles = vec![ProfileInfo {
        id: "claude".into(),
        ..ProfileInfo::default()
    }];
    report.capabilities = [
        "peek",
        "reply",
        "dialog_answers",
        capability::SHOWN_ANSWERS,
        capability::PROMPT_ANSWERS,
    ]
    .map(str::to_owned)
    .to_vec();
    let work = SessionState::Working;
    let mut assistant = session("a1", "Shop: assistant", work, "", 30);
    assistant.status = None;
    report.sessions = vec![
        assistant,
        session("s-search", "Shop: search box", work, "building the box that suggests", 7),
        session("s-coupons", "Shop: coupons expire", work, "tests are running", 26),
        session("s-checkout", "Shop: faster checkout", work, "answering the review of #244", 9),
        session("s-refunds", "Shop: refunds", work, "reading how the payment service refunds", 2),
        session("s-gift", "Shop: gift cards", work, "paying with a card works, the tests are left", 5),
        SessionInfo {
            waiting_for: Some("input needed".into()),
            needs: Some(ASKED.into()),
            dialog: Some("toolu_1".into()),
            dialog_hook: Some("toolu_1".into()),
            asked: Some(Asked {
                text: ASKED.into(),
                more: 0,
            }),
            ..session("s-login", "Shop: login code", SessionState::Blocked, "", 4)
        },
        SessionInfo {
            waiting_for: Some("permission prompt".into()),
            prompt_hooks: vec!["p-1".into()],
            ..session("s-images", "Shop: lazy images", SessionState::Blocked, "", 3)
        },
        SessionInfo {
            status: Some(SessionStatus::Idle),
            finished_at: Some(now_ms() - 5 * 3_600_000),
            result: Some("Done: #236 is merged, the order mail names the day.".into()),
            ..session("s-mails", "Shop: order mails", SessionState::Done, "", 20)
        },
        session("s-wishlist", "Shop: wishlist link", work, "drawing the share sheet", 50),
    ];
    report
}

/// The machine with `token`: it says what its sessions ask, and says yes to all else it is told.
async fn machine_of(f: &Fleet, token: &str) {
    loop {
        let at = "/fleet/v1/commands?wait=5";
        let got = f.req("GET", at, Some(token), None).await;
        let code = got.status();
        let body = got.text().await.unwrap_or_default();
        assert_eq!(code, 200, "{body}");
        let all: Vec<QueuedCommand> = serde_json::from_str(&body).unwrap_or_default();
        for q in all {
            let mut r = CommandResult {
                ok: true,
                ..Default::default()
            };
            let told: String = format!("{:?}", q.command).chars().take(160).collect();
            eprintln!("the machine is told: {told}");
            match &q.command {
                Command::Peek { session_id, .. } => {
                    let label = |l: &str| pooltime_plugin::QuestionOption {
                        label: l.into(),
                        description: None,
                        preview: None,
                    };
                    let asks = pooltime_plugin::Question {
                        question: ASKED.into(),
                        header: None,
                        multi_select: false,
                        options: ["10 minutes", "1 hour", "Until it is used"].map(label).to_vec(),
                    };
                    r.peek = Some(pooltime_plugin::Peek {
                        session_id: session_id.clone(),
                        question: (session_id == "s-login").then(|| {
                            pooltime_plugin::OpenQuestion {
                                tool_use_id: "toolu_1".into(),
                                questions: vec![asks],
                                at: None,
                            }
                        }),
                        ..Default::default()
                    });
                }
                Command::Prompts { .. } => {
                    r.prompts = Some(vec![PermissionPrompt {
                        id: "p-1".into(),
                        digest: "d-1".into(),
                        tool: "Bash".into(),
                        input: vec![PromptField {
                            name: "command".into(),
                            text: "npm install sharp".into(),
                            length: 17,
                            lines: 1,
                            ..Default::default()
                        }],
                        cwd: "/r/shop".into(),
                        asked_at: now_ms() - 3 * 60_000,
                        allowable: true,
                        ..Default::default()
                    }]);
                }
                _ => {}
            }
            let at = format!("/fleet/v1/commands/{}/result", q.id);
            let r = serde_json::to_value(&r).unwrap();
            f.req("POST", &at, Some(token), Some(r)).await;
        }
    }
}

/// A server's list of the shop, as full as a real one; the machine's token.
async fn a_full_list(f: &Fleet) -> (String, Shop<'_>) {
    let m = f.join(Role::Machine, "mini").await;
    let mut report = the_machine();
    f.report(&m, &report).await;
    let v = f.join(Role::View, "owner").await;
    let lists = "/fleet/v1/lists";
    let new = json!({"profile": "claude", "project": "acme/shop", "title": "shop"});
    let made: Value = (f.req("POST", lists, Some(&v), Some(new)).await.json().await).unwrap();
    let mut s = Shop {
        f,
        machine: m.clone(),
        owner: v,
        list: format!("{lists}/{}", made["id"].as_str().unwrap()),
        last: 0,
        sent: 0,
    };
    s.owner("", json!({"assistant": "a1", "running": "on"})).await;

    // How work gets done here: proposed, and the owner's yes.
    let stages = json!([
        {"name": "planned", "group": "waiting"},
        {"name": "building", "group": "moving"},
        {"name": "in review", "group": "moving", "kinds": ["screen", "code"]},
        {"name": "your look", "group": "yours", "kinds": ["screen"], "area": "look", "words": true},
        {"name": "live", "group": "done"},
    ]);
    let why = "So that the list says where each thing is: planned, being built, in review, with you for a look, live.";
    s.tool("list_propose", json!({"stages": stages, "why": why})).await;
    s.says_yes("C1").await;

    // What the owner asked for.
    let first = s
        .asks_for(&[
            ("Search suggests products", "The search box should suggest products while I type.", "screen"),
            ("Faster checkout on phones", "Checkout on a phone takes too many taps, make it faster.", "screen"),
            ("Refund to the card that paid", "A refund has to go back to the card that paid.", "code"),
            ("Login with a one-time code", "Let people log in with a code we mail them instead of a password.", "screen"),
            ("Product images load lazily", "Product images should only load when they scroll into view.", "code"),
        ])
        .await;
    let [search, checkout, refunds, login, images] = first[..] else {
        panic!("{first:?}")
    };
    let (coupons, coupon_parts) = s
        .asks_for_parts(
            ("Coupons that expire", "Coupons should expire.", "code"),
            &[
                ("an end date", "Each one needs an end date.", "code"),
                ("the mail before it ends", "Send a mail three days before one ends.", "code"),
                ("shown in the cart", "Show the end date in the cart.", "screen"),
                ("old ones in the figures", "Leave expired ones out of the sales figures.", "code"),
            ],
        )
        .await;
    let (gifts, gift_parts) = s
        .asks_for_parts(
            ("Gift cards", "I want gift cards in the shop.", "screen"),
            &[
                ("buy one at checkout", "People buy one at checkout.", "code"),
                ("pay with one", "They pay with one like with a coupon.", "code"),
                ("balance on the account page", "The balance stands on the account page.", "screen"),
                ("mail with the code", "The code goes out by mail.", "code"),
                ("a refund goes back on the card", "A refund of such an order goes back on the gift card.", "code"),
            ],
        )
        .await;
    let more = s
        .asks_for(&[
            ("Phone number is asked for again", "The checkout asks for the phone number again although we have it.", "code"),
            ("Dark footer", "Make the footer dark like the header.", "screen"),
            ("Receipt as a PDF", "The receipt should come as a PDF too.", "code"),
            ("Export of the order history", "Let customers export their order history.", "code"),
            ("Sort search results by price", "Search results should sort by price.", "screen"),
            ("Wishlist can be shared", "A wishlist needs a link to share it.", "screen"),
        ])
        .await;
    let [phone, footer, receipt, export, by_price, wishlist] = more[..] else {
        panic!("{more:?}")
    };
    s.asks_for(&[
        ("Compare two products", "Let people compare two products side by side.", "screen"),
        ("Newsletter sign-up", "Put a newsletter sign-up in the footer.", "screen"),
        ("Pick-up in the store", "Offer pick-up in the store as a way of delivery.", "code"),
        ("Guest reviews", "Guests should be able to leave a review.", "screen"),
        ("Price alarm", "A price alarm that mails when something gets cheaper.", "code"),
        ("Saved addresses", "Remember more than one delivery address.", "screen"),
        ("Invoice address differs", "The invoice address can differ from the delivery address.", "screen"),
        ("Order mail in French", "The order confirmation should exist in French.", "code"),
        ("Stock warning below 5", "Warn me when fewer than five of something are left.", "code"),
        ("Back-in-stock mail", "Mail people when something is back in stock.", "code"),
    ])
    .await;
    let small = s
        .asks_for(&[
            ("Cookie banner remembers", "The cookie banner should remember what I chose.", "code"),
            ("Cart keeps items after login", "The cart loses its items when I log in, fix that.", "code"),
            ("Prices with two decimals", "Prices need two decimals everywhere.", "code"),
            ("Live chat widget", "Try a live chat widget.", "screen"),
            ("Footer links to the returns page", "The footer link to the returns page is dead.", "code"),
            ("Receipt shows the order day", "The receipt should show the day of the order.", "code"),
            ("Coupon field takes lower case", "The coupon field should take lower case too.", "code"),
        ])
        .await;
    let [cookies, cart_keeps, decimals, chat, returns, order_day, lower_case] = small[..] else {
        panic!("{small:?}")
    };
    let looks = s
        .asks_for(&[
            ("Cart page in the new look", "Give the cart page the new look.", "screen"),
            ("Picture for an empty cart", "An empty cart needs a friendly picture.", "screen"),
            ("Sale badge on product tiles", "Put a sale badge on reduced products.", "screen"),
        ])
        .await;

    // What the assistant came across by itself.
    for (title, words, own) in [
        ("Cart total is off by a cent", "With a percent coupon and three items the total is one cent too high.", "The coupon session's tests show it; nobody asked for it."),
        ("Search ignores umlauts", "A search for a word with an umlaut finds nothing when it is typed without.", "Seen while the search box was built."),
        ("Two image sizes are never used", "The build makes two sizes of every product image that no page asks for.", "The image session came across it."),
        ("Password reset mail lands in spam", "The mail to reset a password has no sender name, so mail services take it for spam.", "Seen in the mail log while the order mails were done."),
    ] {
        let args = json!({"title": title, "words": words, "kind": "code", "own": own});
        s.tool("list_add", args).await;
    }

    // Who is on what, and how far it is.
    let pull = |n: u32| format!("https://github.com/acme/shop/pull/{n}");
    s.set(search, json!({"who": ["s-search"], "line": "the index is built, the box is left"})).await;
    s.set(checkout, json!({"who": ["s-checkout"], "links": [pull(244)]})).await;
    s.pass(checkout, "building", "faster checkout: all tests pass").await;
    s.pass(checkout, "in review", "faster checkout: #244 has its review").await;
    s.set(checkout, json!({"line": "#244 is reviewed, 3 taps instead of 7"})).await;
    s.set(refunds, json!({"who": ["s-refunds"], "line": "reads how the payment service refunds"})).await;
    s.set(login, json!({"who": ["s-login"]})).await;
    s.set(images, json!({"who": ["s-images"], "links": [pull(247)], "line": "#247, a package is missing"})).await;
    s.set(coupons, json!({"who": ["s-coupons"]})).await;
    s.close(coupon_parts[0], "coupons expire: #231 is merged and out", "Each coupon has an end date, set where it is made. #231").await;
    s.close(coupon_parts[1], "coupons expire: #235 is merged and out", "A mail goes out three days before. #235").await;
    s.set(coupon_parts[2], json!({"who": ["s-coupons"], "line": "the date shows, its colour is left"})).await;
    s.close(gift_parts[0], "gift cards: #228 is merged and out", "A gift card can be bought at checkout, from 10 to 200 €. #228").await;
    s.close(gift_parts[3], "gift cards: #233 is merged and out", "The code goes out in a mail of its own. #233").await;
    s.set(gift_parts[1], json!({"who": ["s-gift"], "links": [pull(249)], "line": "paying works, the tests are left"})).await;
    let after = json!([format!("R{}", gift_parts[1])]);
    s.set(gift_parts[2], json!({"next": {"what": "after paying with one works", "after": after}})).await;
    s.set(gift_parts[4], json!({"next": {"what": "after paying with one works", "after": after}})).await;
    s.set(phone, json!({"who": ["s-mails"]})).await;
    let next = json!({"what": "waits for the delivery service's answer", "look": "1d"});
    s.set(phone, json!({"who": [], "next": next, "line": "asked the delivery service which number it needs"})).await;
    s.pass(footer, "building", "order mails: the footer is dark on every page").await;
    s.set(footer, json!({"links": [pull(246)], "next": {"what": "waits for its checks", "look": "4h"}})).await;
    s.pass(receipt, "in review", "order mails: #239 is reviewed and merged").await;
    let next = json!({"what": "goes out with the next release", "after": ["release"], "look": "3d"});
    s.set(receipt, json!({"links": [pull(239)], "line": "#239 is merged", "next": next})).await;
    s.pass(export, "live", "order mails: the export is out since this morning").await;
    s.pass(by_price, "building", "search box: sorting works in the tests").await;
    s.set(wishlist, json!({"who": ["s-wishlist"], "line": "the share sheet is drawn"})).await;

    // Three looks that the owner said yes to, each as the assistant would have picked.
    let mut asked = Vec::new();
    for (r, text, title) in [
        (looks[0], "Cart page in the new look: is this it?", "cart page"),
        (looks[1], "The picture for an empty cart: this one?", "empty cart"),
        (looks[2], "Sale badge on the product tiles: like this?", "sale badge"),
    ] {
        s.pass(r, "building", &format!("{title}: built, all tests pass")).await;
        s.pass(r, "in review", &format!("{title}: reviewed")).await;
        let q = s
            .ask(json!({
                "text": text, "kind": "look", "request": format!("R{r}"), "stage": "your look",
                "options": [{"label": "Yes, that is it"}, {"label": "Not yet"}], "yes": 1, "pick": 1,
                "why": "it matches the product page you approved", "areas": {"look": "some"},
            }))
            .await;
        s.answers(&q, 1).await;
        asked.push(q);
    }
    s.tool("list_show", json!({})).await;
    s.close(looks[0], "cart page: #221 is merged and out", "The cart page has the new look. #221").await;
    s.close(looks[1], "empty cart: #224 is merged and out", "An empty cart shows the basket with a leaf. #224").await;
    s.close(cookies, "order mails: #212 is out", "The banner remembers the choice for a year. #212").await;
    s.close(cart_keeps, "order mails: #214 is out", "The cart is kept through a login. #214").await;
    s.close(decimals, "order mails: #217 is out", "Every price has two decimals, also in mails. #217").await;
    s.owner(&format!("/requests/R{chat}/drop"), json!({"why": "too dear for now"})).await;

    // It proposes to decide more itself, from those three answers.
    let examples: Vec<Value> = asked
        .iter()
        .map(|q| json!({"question": q, "would": "would have gone ahead: it matches what you approved"}))
        .collect();
    let why = "Three times in a row you said yes to a look that matched pictures you had approved.";
    s.tool("list_propose", json!({"level": {"area": "look", "to": "some"}, "why": why, "examples": examples})).await;

    // The owner lets it merge fixes, and says what a fix is.
    let areas = s.read().await["areas"].clone();
    let merge = areas.as_array().unwrap().iter().find(|a| a["area"] == "merge");
    let some = merge.unwrap()["offered"].as_array().unwrap().iter();
    let does = some.clone().find(|o| o["level"] == "some").unwrap()["does"].clone();
    s.owner("/levels", json!({"area": "merge", "level": "some", "from": "ask", "does": does})).await;
    let rule = "A newer version of a library is a fix, as long as all tests pass.";
    s.owner("/rules", json!({"area": "merge", "text": rule})).await;
    let saturday = "Can people pick a Saturday for delivery? And the order mail should name the parcel service.";
    let unsorted = s.says(saturday).await;
    s.tool("list_show", json!({})).await;

    // The owner leaves the page. What comes now is new to them.
    a_moment(30).await;
    let now = s.read().await["now"].clone();
    // All but the last were in view, with what became of them.
    let seen: Vec<String> = (1..=7).map(|n| format!("M{n}")).collect();
    s.owner("/left", json!({"at": now, "seen": seen})).await;
    a_moment(30).await;

    let sorted = json!({
        "message": unsorted,
        "requests": [{"title": "Order mail names the parcel service", "kind": "code",
            "words": "the order mail should name the parcel service"}],
        "left_out": [{"quote": "Can people pick a Saturday for delivery?", "why":
            "Not today: the delivery service has it for 2 € more per parcel, and it is off in your contract."}],
    });
    s.tool("list_sort", sorted).await;
    let decided = json!({
        "what": "Merged #243, the footer link to the returns page", "why": "a fix, and all checks are green",
        "areas": {"merge": "some"}, "undo": "revert #243", "request": format!("R{returns}"),
    });
    s.tool("list_decide", decided).await;
    s.close(returns, "order mails: #243 is merged and out", "The footer link leads to the returns page again. #243").await;
    let decided = json!({
        "what": "Merged #251, a newer date library", "why": "your rule: a newer library is a fix",
        "areas": {"merge": "some"}, "undo": "revert #251", "rule": "L1",
    });
    s.tool("list_decide", decided).await;
    s.close(order_day, "order mails: #236 is merged and out", "The receipt shows the day of the order. #236").await;
    s.close(lower_case, "coupons expire: #238 is merged and out", "The coupon field takes any case. #238").await;
    s.close(looks[2], "sale badge: #241 is merged and out", "Reduced products have a red badge with the percent. #241").await;

    // What waits for the owner.
    let detail = "Today shipping is free from 60 €.\n\n\
        - **From 40 €**: about 6 of 10 orders would ship free. That costs about 310 € a month.\n\
        - **From 50 €**: about 4 of 10 orders, about 180 € a month.\n\n\
        The two shops you compare with start at 49 € and at 50 €.";
    s.ask(json!({
        "text": "Free shipping from which order value?", "kind": "price",
        "options": [
            {"label": "From 40 €", "text": "more orders, about 310 € a month"},
            {"label": "From 50 €", "text": "about 180 € a month"},
            {"label": "Keep 60 €"},
        ],
        "pick": 2, "why": "you chose the careful price for gift wrapping too", "detail": detail, "areas": {},
    }))
    .await;
    s.ask(json!({
        "text": "Delete the 412 carts that nobody opened for a year?", "kind": "data",
        "options": [{"label": "Delete them"}, {"label": "Keep them"}], "yes": 1, "for_good": true,
        "detail": "None of them became an order. They make the nightly figures slow.", "areas": {},
    }))
    .await;
    s.ask(json!({
        "text": "Faster checkout on phones: 3 taps instead of 7. Is this the look?", "kind": "look",
        "request": format!("R{checkout}"), "stage": "your look",
        "options": [{"label": "Yes, that is it"}, {"label": "Not yet"}], "yes": 1,
        "pictures": [{"path": "/r/shop/.scratch/checkout-phone.png", "caption": "The new checkout on a phone"}],
    }))
    .await;

    // The session on the wishlist is gone.
    for gone in report.sessions.iter_mut().filter(|x| x.session_id == "s-wishlist") {
        (gone.state, gone.status, gone.detail) = (SessionState::Stopped, None, None);
        gone.finished_at = Some(now_ms() - 3_600_000);
    }
    assert_eq!(f.report(&m, &report).await.status(), 200);
    let _ = (gifts, by_price);
    (m, s)
}

/// An xterm colour by its number.
fn xterm(n: u8) -> String {
    const FIRST: [&str; 16] = [
        "#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5",
        "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#ffffff",
    ];
    let step = |v: u8| if v == 0 { 0 } else { 55 + 40 * u32::from(v) };
    match n {
        0..16 => FIRST[usize::from(n)].into(),
        16..232 => {
            let n = n - 16;
            format!("#{:02x}{:02x}{:02x}", step(n / 36), step(n / 6 % 6), step(n % 6))
        }
        _ => {
            let v = 8 + 10 * u32::from(n - 232);
            format!("#{v:02x}{v:02x}{v:02x}")
        }
    }
}

/// What the view's terminal shows, as a page of HTML.
fn html(view: &View, (cols, rows): (u16, u16), title: &str) -> String {
    let s = view.screen.screen();
    let colour = |c: vt100::Color, other: &str| match c {
        vt100::Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        vt100::Color::Idx(n) => xterm(n),
        vt100::Color::Default => other.to_owned(),
    };
    let mut out = String::new();
    for y in 0..rows {
        // The cells of a row that look the same share one tag.
        let mut run: Option<(String, String)> = None;
        for x in 0..cols {
            let c = s.cell(y, x).unwrap();
            if c.is_wide_continuation() {
                continue;
            }
            let mut fg = colour(c.fgcolor(), "#d8d8d8");
            let mut bg = colour(c.bgcolor(), "transparent");
            if c.inverse() {
                let dark = if bg == "transparent" { "#141414".into() } else { bg };
                (fg, bg) = (dark, fg);
            }
            if !s.hide_cursor() && s.cursor_position() == (y, x) {
                (fg, bg) = ("#141414".into(), "#d8d8d8".into());
            }
            let mut style = format!("color:{fg};background:{bg}");
            for (is, how) in [
                (c.bold(), ";font-weight:bold"),
                (c.dim(), ";opacity:.6"),
                (c.italic(), ";font-style:italic"),
                (c.underline(), ";text-decoration:underline"),
            ] {
                if is {
                    style += how;
                }
            }
            let text = if c.has_contents() { c.contents() } else { " " };
            let text = text.replace('&', "&amp;").replace('<', "&lt;");
            match &mut run {
                Some((same, all)) if *same == style => *all += &text,
                _ => {
                    if let Some((style, all)) = run.replace((style, text)) {
                        out += &format!("<b style=\"{style}\">{all}</b>");
                    }
                }
            }
        }
        if let Some((style, all)) = run {
            out += &format!("<b style=\"{style}\">{all}</b>");
        }
        out.push('\n');
    }
    format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{title}</title>\
         <body style=\"background:#141414;margin:16px\">\
         <pre style=\"font:14px/1.25 Menlo,Consolas,monospace;font-weight:normal;color:#d8d8d8\">{out}</pre>\n"
    )
}

/// The screens of one size of terminal, numbered as they are taken.
struct Shots {
    folder: PathBuf,
    size: (u16, u16),
    taken: usize,
    /// What wasn't reached.
    skipped: Vec<String>,
}

impl Shots {
    fn text(view: &View) -> String {
        let s = view.screen.screen();
        let cols = s.size().1.get();
        s.rows(0, cols).collect::<Vec<_>>().join("\n")
    }

    /// The screen without the ages at the ends of its rows, which tick.
    fn steady(view: &View) -> String {
        let age = |t: &str| {
            let digits = t.trim_end_matches(['s', 'm', 'h', 'd']);
            digits.len() + 1 == t.len() && digits.chars().all(|c| c.is_ascii_digit())
        };
        let one = |l: &str| {
            let l = l.trim_end();
            match l.rsplit_once(' ') {
                Some((before, last)) if age(last) => before.trim_end().to_owned(),
                _ => l.to_owned(),
            }
        };
        let text = Shots::text(view);
        text.lines().map(one).collect::<Vec<_>>().join("\n")
    }

    /// Until the screen stays as it is for a while.
    async fn settle(view: &mut View) -> String {
        view.read();
        let (mut last, mut same) = (Shots::steady(view), 0);
        for _ in 0..80 {
            a_moment(50).await;
            view.read();
            let now = Shots::steady(view);
            same = if now == last { same + 1 } else { 0 };
            last = now;
            if same >= 8 {
                break;
            }
        }
        last
    }

    /// Press `keys` and wait for the screen to change; whether it did.
    async fn press(view: &mut View, keys: &[u8]) -> bool {
        view.read();
        let before = Shots::steady(view);
        view.keys(keys);
        for _ in 0..40 {
            a_moment(30).await;
            view.read();
            if Shots::steady(view) != before {
                a_moment(100).await;
                view.read();
                return true;
            }
        }
        false
    }

    async fn take(&mut self, view: &mut View, what: &str) -> String {
        Shots::settle(view).await;
        self.take_now(view, what)
    }

    /// The screen as it is at this moment.
    fn take_now(&mut self, view: &mut View, what: &str) -> String {
        view.read();
        let text = Shots::text(view);
        self.taken += 1;
        let (cols, rows) = self.size;
        let name = format!("{cols}x{rows}_{:02}_{what}", self.taken);
        let page = html(view, self.size, &name);
        std::fs::write(self.folder.join(format!("{name}.html")), page).unwrap();
        let trimmed: Vec<&str> = text.lines().map(str::trim_end).collect();
        std::fs::write(self.folder.join(format!("{name}.txt")), trimmed.join("\n") + "\n").unwrap();
        eprintln!("--- {name}");
        text
    }

    /// Whether the cursor stands on a row that says `what`.
    fn on(view: &View, what: &str) -> bool {
        let text = Shots::text(view);
        text.lines().any(|l| l.contains('❯') && l.contains(what))
    }

    /// `↓` until the cursor stands on a row that says `what`; whether it got there.
    async fn down_to(&mut self, view: &mut View, what: &str) -> bool {
        let mut stuck = 0;
        for _ in 0..300 {
            if Shots::on(view, what) {
                return true;
            }
            stuck = if Shots::press(view, DOWN).await { 0 } else { stuck + 1 };
            if stuck > 1 {
                break;
            }
        }
        self.skipped.push(format!("the cursor never got to {what:?}"));
        false
    }

    /// Open what the row that says `what` leads to, and take it as `name`; whether it got there.
    async fn opens(&mut self, view: &mut View, what: &str, name: &str) -> bool {
        let there = self.down_to(view, what).await;
        if there {
            Shots::enter(view).await;
            self.take(view, name).await;
        }
        there
    }

    /// Unfold the fold `name`, or fold it.
    async fn fold(&mut self, view: &mut View, name: &str, open: bool) {
        let (closed, opened) = (format!("▸ {name}"), format!("▾ {name}"));
        Shots::to_the_top(view).await;
        let mut stuck = 0;
        for _ in 0..300 {
            let is_open = Shots::on(view, &opened);
            if is_open || Shots::on(view, &closed) {
                if is_open != open {
                    Shots::enter(view).await;
                    if !Shots::on(view, if open { &opened } else { &closed }) {
                        let what = if open { "unfold" } else { "fold" };
                        self.skipped.push(format!("enter on {name:?} did not {what} it"));
                    }
                }
                return;
            }
            stuck = if Shots::press(view, DOWN).await { 0 } else { stuck + 1 };
            if stuck > 1 {
                break;
            }
        }
        self.skipped.push(format!("the cursor never got to the fold {name:?}"));
    }

    /// All of the page from its top, with the wheel: that moves the page and not the cursor, so no
    /// row is left out. `first`: the top too.
    async fn wheel(&mut self, view: &mut View, name: &str, first: bool) {
        Shots::to_the_top(view).await;
        if first {
            self.take(view, &format!("{name}-1")).await;
        }
        let turns = usize::from(self.size.1.saturating_sub(8) / 3).max(1);
        let mut last = Shots::steady(view);
        for i in 2..60 {
            for _ in 0..turns {
                view.keys(WHEEL_DOWN);
                a_moment(40).await;
            }
            let now = Shots::settle(view).await;
            if now == last {
                break;
            }
            last = now;
            self.take(view, &format!("{name}-{i}")).await;
        }
    }

    async fn to_the_top(view: &mut View) {
        for _ in 0..30 {
            view.keys(PAGE_UP);
            a_moment(40).await;
        }
        Shots::settle(view).await;
    }

    /// `enter`, once the screen was up long enough for it to count.
    async fn enter(view: &mut View) {
        a_moment(1700).await;
        view.keys(ENTER);
        Shots::settle(view).await;
    }

    async fn esc(view: &mut View) {
        a_moment(1700).await;
        view.keys(ESC);
        Shots::settle(view).await;
    }
}

/// The built view in a terminal of `size`, joined to `f`, on its list of sessions.
async fn the_view(f: &Fleet, size: (u16, u16)) -> View {
    let home = tempfile::tempdir().unwrap();
    let code = (f.auth.auth)
        .create_join_code(
            Role::View,
            "desk",
            JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    pooltime::fleet::view::client::join(&home.path().join("fleet"), &code)
        .await
        .unwrap();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
    // The rig's proxy that leads nowhere is not for the server.
    cmd.env("NO_PROXY", "127.0.0.1");
    let mut view = View::start_sized(cmd, home, &f.base, size);
    view.shows("assistant").await;
    view
}

/// All the screens of one size.
async fn shots_of(f: &Fleet, folder: &std::path::Path, size: (u16, u16)) -> Vec<String> {
    let mut o = Shots {
        folder: folder.to_owned(),
        size,
        taken: 0,
        skipped: Vec::new(),
    };
    let mut view = the_view(f, size).await;
    o.take(&mut view, "sessions-list").await;
    // The cursor starts on the first session that needs input; the assistant's row is above.
    for _ in 0..20 {
        if Shots::on(&view, "Shop: assistant") {
            break;
        }
        Shots::press(&mut view, UP).await;
    }
    assert!(Shots::on(&view, "Shop: assistant"), "{}", Shots::text(&view));
    o.take(&mut view, "on-the-assistant").await;
    // Until the view knows of the list, `enter` on the assistant's row tries to open its session.
    let on_page = |view: &View| {
        let text = Shots::text(view);
        (1..10).any(|n| text.contains(&format!("{n} to answer")))
    };
    for _ in 0..30 {
        view.read();
        if on_page(&view) {
            break;
        }
        view.keys(ENTER);
        a_moment(2000).await;
    }
    assert!(on_page(&view), "no page:\n{}", Shots::text(&view));
    // The open question is a session's: the view reads what it asks from its machine.
    let first = o.take_now(&mut view, "first-look");
    let read = o.take(&mut view, "first-look-a-moment-later").await;
    if read == first {
        o.skipped.push("the first look was the same a moment later".into());
    }

    // All of it, a page at a time.
    let mut last = Shots::steady(&view);
    for i in 2..40 {
        view.keys(PAGE_DOWN);
        let now = Shots::settle(&mut view).await;
        if now == last {
            break;
        }
        last = now;
        o.take(&mut view, &format!("page-{i}")).await;
    }
    o.wheel(&mut view, "wheel", false).await;

    // Back at the top: a number on the open question, and words in the field.
    Shots::to_the_top(&mut view).await;
    o.take(&mut view, "back-at-the-top").await;
    a_moment(1700).await;
    view.keys(b"1");
    o.take(&mut view, "pressed-1").await;
    view.keys(BACKSPACE);
    Shots::settle(&mut view).await;
    view.keys(b"gift wrapping should cost 2 euro");
    o.take(&mut view, "typed-a-wish").await;
    view.keys(CTRL_C);
    Shots::settle(&mut view).await;

    // Each of the other things that wait, opened. Nothing is answered.
    Shots::to_the_top(&mut view).await;
    o.opens(&mut view, "wants your permission", "permission-open").await;
    o.opens(&mut view, "Free shipping", "question-with-detail-open").await;
    o.opens(&mut view, "Delete the 412", "question-for-good-open").await;
    o.opens(&mut view, "Faster checkout on phones: 3 taps", "question-about-a-look-open").await;
    o.opens(&mut view, "⇄", "proposal-open").await;
    Shots::esc(&mut view).await;
    o.take(&mut view, "proposal-closed-again").await;

    // One request in the middle of the list, opened.
    Shots::to_the_top(&mut view).await;
    if o.down_to(&mut view, "Refund to the").await {
        o.take(&mut view, "on-a-request").await;
        Shots::enter(&mut view).await;
        o.take(&mut view, "request-open").await;
        Shots::esc(&mut view).await;
        o.take(&mut view, "request-closed-again").await;
    }
    // One with parts.
    if o.opens(&mut view, "Coupons that expire", "request-with-parts-open").await {
        Shots::esc(&mut view).await;
    }

    // The sessions.
    Shots::to_the_top(&mut view).await;
    if o.down_to(&mut view, "Sessions").await {
        o.take(&mut view, "on-sessions").await;
        Shots::enter(&mut view).await;
        o.take(&mut view, "sessions-open").await;
        view.keys(PAGE_DOWN);
        o.take(&mut view, "sessions-open-page-down").await;
    }

    // How work gets done here.
    Shots::to_the_top(&mut view).await;
    if o.opens(&mut view, "How work gets done", "how-work-gets-done").await {
        Shots::esc(&mut view).await;
    }

    // Everything unfolded, from the top to the end; then folded again.
    const FOLDS: [&str; 7] = [
        "went out",
        "decided without you",
        "waits for your answer",
        "not started",
        "done",
        "Found, not started",
        "Sessions",
    ];
    for fold in FOLDS {
        o.fold(&mut view, fold, true).await;
    }
    o.wheel(&mut view, "unfolded", true).await;
    for fold in FOLDS {
        o.fold(&mut view, fold, false).await;
    }

    // What it decides, an area of it, and the way back out.
    Shots::to_the_top(&mut view).await;
    if o.down_to(&mut view, "areas").await {
        o.take(&mut view, "on-what-it-decides").await;
        Shots::enter(&mut view).await;
        o.take(&mut view, "what-it-decides").await;
        if o.down_to(&mut view, "Merging").await {
            Shots::enter(&mut view).await;
            o.take(&mut view, "first-area-open").await;
        }
        for n in 1..=4 {
            Shots::esc(&mut view).await;
            let now = o.take(&mut view, &format!("esc-{n}")).await;
            if n >= 2 && now.contains("Claude Code fleet") {
                break;
            }
        }
    }
    o.skipped
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "writes pictures for the redesign"]
async fn redesign_shots() {
    let Ok(folder) = std::env::var("REDESIGN_SHOTS") else {
        return;
    };
    let folder = PathBuf::from(folder);
    std::fs::create_dir_all(&folder).unwrap();
    let mut skipped = Vec::new();
    // `REDESIGN_ONLY=80x24` for one size.
    let only = std::env::var("REDESIGN_ONLY").ok();
    for size in [(140u16, 40u16), (120, 30), (80, 24)] {
        if only.as_ref().is_some_and(|o| *o != format!("{}x{}", size.0, size.1)) {
            continue;
        }
        // A server of its own for each size: a view that leaves the page says so, and what was new
        // to the owner is no longer.
        let f = start_in(|dir| Settings {
            fleet_db: Some(dir.join("fleet.db")),
            stale_after: Duration::from_secs(3600),
            ..Settings::default()
        })
        .await;
        let (m, mut shop) = a_full_list(&f).await;
        let list = serde_json::to_string_pretty(&shop.read().await).unwrap();
        std::fs::write(folder.join("list.json"), list).unwrap();
        let serve = machine_of(&f, &m);
        let owner = shots_of(&f, &folder, size);
        let missed = tokio::select! {
            () = serve => unreachable!(),
            missed = owner => missed,
        };
        skipped.extend(missed.into_iter().map(|s| format!("{}x{}: {s}", size.0, size.1)));
        // What the assistant is shown of the same list, after the owner was there.
        let shown = shop.tool("list_show", json!({"all": true})).await;
        std::fs::write(folder.join("list_show.txt"), shown).unwrap();
    }
    std::fs::write(folder.join("skipped.txt"), skipped.join("\n")).unwrap();
    eprintln!("skipped: {skipped:#?}");
}
