//! Today's page with a list as full as a real one, for the redesign's "today" pictures. Not part of the build:
//! copy it to `src/fleet/view/page/tests/redesign.rs`, add `mod redesign;` to `src/fleet/view/page/tests.rs`, then
//! `REDESIGN=<folder> cargo test --lib page::tests::redesign -- --ignored` writes each screen as HTML and text.

use super::levels::{at, change, decided, shop};
use super::shots::{html, open};
use super::*;
use crate::fleet::list::levels::Area;

fn big() -> (Value, Snapshot) {
    let mut l = shop(&["Q1", "Q4", "Q6"]);
    decided(&mut l);
    l["changes"]["C1"] = change();
    let build = &["planned"][..];
    let review = &["planned", "building"][..];
    let merged = &["planned", "building", "in review"][..];
    let soon = NOW + HOUR;
    let reqs = l["requests"].as_object_mut().unwrap();
    let mut n = 60;
    let mut add = |r: Value| {
        n += 1;
        reqs.insert(format!("R{n}"), r);
        n
    };
    add(on(request("Search suggests products", build, "the index is built, the box is left", 7 * HOUR), "search"));
    add(on(request("Vouchers that expire", build, "2 of 4 parts done", 2 * DAY), "vouchers"));
    let vouchers = 62;
    add(next(request("Export of the order history", build, "started", 50 * MINUTE), "x", soon));
    add(next(request("Phone number is asked for again", build, "", 8 * HOUR),
        "waits for the delivery service's answer, looked at again tomorrow", NOW + DAY));
    add(on(request("Faster checkout on phones", review, "#244, one remark left", 3 * HOUR), "checkout"));
    add(next(request("Dark footer", review, "#246, waits for its checks", 40 * MINUTE), "x", soon));
    add(next(request("Footer links to the returns page", merged, "#243, merged: a fix", 5 * HOUR), "x", soon));
    add(next(request("Receipt as a PDF", merged, "#239, you said yes", 2 * DAY), "x", soon));
    for (i, t) in ["Gift cards", "Compare two products", "Newsletter sign-up", "Pick-up in the store",
        "Guest reviews", "Price alarm"].iter().enumerate() {
        add(request(t, &[], "", 6 * DAY - i as u64 * HOUR));
    }
    for (t, done) in [("an end date", true), ("the mail before it ends", true),
        ("shown in the cart", false), ("old ones in the figures", false)] {
        let mut p = request(t, &["planned"], "", 2 * DAY);
        p["parent"] = json!(vouchers);
        if done {
            p["closed_at"] = json!(NOW - 3 * HOUR);
        }
        add(p);
    }
    // What the owner wrote since, and what became of it.
    let mut m = json!({"text": "can people pick a saturday?", "at": NOW - 6 * HOUR, "source": "pressed"});
    m["sorted_at"] = json!(NOW - 4 * HOUR);
    m["left_out"] = json!([{"quote": "can people pick a saturday?", "why":
        "Not today: the delivery service has it for 2 € more per parcel, but it is off in your contract."}]);
    l["messages"]["M2"] = m;
    l["messages"]["M3"] = json!({"text": "gift wrapping should cost 2 euro", "at": NOW - 2 * MINUTE, "source": "pressed"});
    l["about"]["stages"].as_array_mut().unwrap().push(json!({"name": "live", "group": "done"}));
    l["about"]["left_at"] = json!(NOW - 14 * HOUR);

    let mut f = fleet();
    let work = SessionState::Working;
    f.sessions.push(session("search", work, "building the box"));
    f.sessions.push(session("vouchers", work, "tests are running"));
    f.sessions.push(session("checkout", work, "answering the review"));
    f.sessions.push(session("nightly figures", SessionState::Done, "waits for its schedule, next at 02:00"));
    f.sessions.push(session("mails", SessionState::Done, "done: #236 is merged"));
    (l, f)
}

struct Out(String, usize);

impl Out {
    fn take(&mut self, size: (u16, u16), what: &str, p: &mut Page_) {
        self.1 += 1;
        let name = format!("{}x{}_{:02}_{what}", size.0, size.1, self.1);
        let folder = std::path::Path::new(&self.0);
        std::fs::write(folder.join(format!("{name}.html")), html(p)).unwrap();
        std::fs::write(folder.join(format!("{name}.txt")), p.screen()).unwrap();
    }
}

#[test]
#[ignore = "writes pictures for the redesign"]
fn redesign() {
    let Ok(folder) = std::env::var("REDESIGN") else {
        return;
    };
    std::fs::create_dir_all(&folder).unwrap();
    for size in [(140u16, 40u16), (120, 30), (80, 24)] {
        let mut o = Out(folder.clone(), 0);
        let (l, f) = big();
        let mut p = open(&l, f.clone(), size);
        o.take(size, "first-look", &mut p);
        // All of it, a page at a time.
        let mut last = p.screen();
        for i in 2..12 {
            p.key(KeyCode::PageDown);
            let s = p.screen();
            if s == last {
                break;
            }
            last = s;
            o.take(size, &format!("page-{i}"), &mut p);
        }
        // Answering.
        let mut p = open(&l, f.clone(), size);
        p.key(KeyCode::Char('1'));
        o.take(size, "pressed-1", &mut p);
        p.key(KeyCode::Enter);
        o.take(size, "answered", &mut p);
        // A wish.
        let mut p = open(&l, f.clone(), size);
        p.write("the receipt mail should show the delivery day too");
        o.take(size, "typing-a-wish", &mut p);
        // Esc from the open question: the closed page.
        let mut p = open(&l, f.clone(), size);
        p.quick(KeyCode::Esc);
        o.take(size, "after-esc", &mut p);
        // One request open.
        at(&mut p, Spot::Request(8));
        o.take(size, "on-a-request", &mut p);
        p.key(KeyCode::Enter);
        o.take(size, "request-open", &mut p);
        // The proposal.
        let mut p = open(&l, f.clone(), size);
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Question(Key::Change(1)));
        p.key(KeyCode::Enter);
        o.take(size, "proposal-open", &mut p);
        // Sessions.
        let mut p = open(&l, f.clone(), size);
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Fold(Fold::Sessions));
        o.take(size, "on-sessions", &mut p);
        p.key(KeyCode::Enter);
        o.take(size, "sessions-open", &mut p);
        // What it decides.
        let mut p = open(&l, f.clone(), size);
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Decides);
        o.take(size, "on-what-it-decides", &mut p);
        p.key(KeyCode::Enter);
        o.take(size, "what-it-decides", &mut p);
        at(&mut p, Spot::Area(Area::Release));
        p.key(KeyCode::Enter);
        o.take(size, "area-open", &mut p);
        p.quick(KeyCode::Down);
        o.take(size, "area-down", &mut p);
        p.key(KeyCode::Enter);
        o.take(size, "change-the-level", &mut p);
        p.key(KeyCode::Esc);
        o.take(size, "level-esc-1", &mut p);
        p.key(KeyCode::Esc);
        o.take(size, "level-esc-2", &mut p);
        p.key(KeyCode::Esc);
        o.take(size, "level-esc-3", &mut p);
        // How work gets done.
        let mut p = open(&l, f.clone(), size);
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Ways);
        p.key(KeyCode::Enter);
        o.take(size, "how-work-gets-done", &mut p);
        // Find.
        let mut p = open(&l, f.clone(), size);
        p.ctrl('f');
        p.write("cart");
        o.take(size, "find", &mut p);
    }
}
