//! The screens of the approved pictures, drawn by the real code, to hold beside those pictures:
//! `PAGE_SHOTS=<folder> cargo test --lib page::tests::shots -- --ignored` writes each as HTML.

use std::path::Path;

use ratatui::style::{Color, Modifier};

use super::asked::{able, ask, at_dialog, at_prompts, colour, install, note, of};
use super::*;
use crate::fleet::proto::AskedBefore;

/// The day with only the questions `keep` of its list, and without what a session waits for.
pub(super) fn less(keep: &[&str]) -> (Value, Snapshot) {
    let mut l = day();
    l["questions"]
        .as_object_mut()
        .unwrap()
        .retain(|k, _| keep.contains(&k.as_str()));
    // What only waited for the others' answers isn't there either.
    for (q, r) in [
        ("Q1", "R1"),
        ("Q2", "R2"),
        ("Q4", "R3"),
        ("Q5", "R4"),
        ("Q7", "R5"),
    ] {
        if !keep.contains(&q) {
            l["requests"].as_object_mut().unwrap().remove(r);
        }
    }
    l["about"]["left_at"] = json!(NOW - HOUR);
    let mut f = fleet();
    f.sessions.retain(|s| s.info.name != "Shop: images");
    (l, f)
}

pub(super) fn open(list: &Value, fleet: Snapshot, size: (u16, u16)) -> Page_ {
    let mut p = Page_::open(list, size);
    p.app.lists.page = None;
    p.app.set_snapshot(fleet);
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    p.screen();
    p.come(list);
    p
}

pub(super) fn html(p: &mut Page_) -> String {
    screen_html(&p.app, p.now, NOW, p.size)
}

/// What `app` shows, as HTML.
pub(in crate::fleet::view) fn screen_html(
    app: &App,
    now: Instant,
    now_ms: u64,
    size: (u16, u16),
) -> String {
    let mut term = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
    term.draw(|f| {
        render(f, app, now, now_ms);
    })
    .unwrap();
    let at = term.get_cursor_position().unwrap();
    let buf = term.backend().buffer().clone();
    let colour = |c: Color, other: &str| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::White => "#ffffff".into(),
        _ => other.to_owned(),
    };
    let mut out = String::new();
    for y in 0..size.1 {
        for x in 0..size.0 {
            let c = &buf[(x, y)];
            let mut fg = colour(c.fg, "#d8d8d8");
            let mut bg = colour(c.bg, "transparent");
            // Without a cursor the terminal has it at the start.
            if (at.x, at.y) == (x, y) && (x, y) != (0, 0) {
                (fg, bg) = ("#141414".into(), "#d8d8d8".into());
            }
            let bold = if c.modifier.contains(Modifier::BOLD) {
                "bold"
            } else {
                "normal"
            };
            let text = c.symbol().replace('&', "&amp;").replace('<', "&lt;");
            out +=
                &format!("<b style=\"color:{fg};background:{bg};font-weight:{bold}\">{text}</b>");
        }
        out.push('\n');
    }
    out
}

struct Shots(Vec<(String, String, String)>);

impl Shots {
    fn take(&mut self, picture: &str, says: &str, p: &mut Page_) {
        self.0.push((picture.into(), says.into(), html(p)));
    }
}

/// What a terminal of `cols` x `rows` shows of `bytes`.
fn terminal(bytes: &[u8], (cols, rows): (u16, u16)) -> String {
    let mut p = vt100::Parser::new(rows.try_into().unwrap(), cols.try_into().unwrap(), 0);
    p.process(bytes);
    let s = p.screen();
    let colour = |c: vt100::Color, other: &str| match c {
        vt100::Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => other.to_owned(),
    };
    let mut out = String::new();
    for y in 0..rows {
        for x in 0..cols {
            let c = s.cell(y, x).unwrap();
            let (fg, bg) = match s.cursor_position() == (y, x) {
                true => ("#141414".into(), "#d8d8d8".into()),
                false => (
                    colour(c.fgcolor(), "#d8d8d8"),
                    colour(c.bgcolor(), "transparent"),
                ),
            };
            let bold = if c.bold() { "bold" } else { "normal" };
            let text = if c.has_contents() { c.contents() } else { " " };
            let text = text.replace('&', "&amp;").replace('<', "&lt;");
            out +=
                &format!("<b style=\"color:{fg};background:{bg};font-weight:{bold}\">{text}</b>");
        }
        out.push('\n');
    }
    out
}

/// The chat of the approved picture, as a session draws it on its screen of `cols` x `rows`.
fn a_chat(cols: u16, rows: u16) -> Vec<u8> {
    let (grey, rule) = ("\x1b[38;2;153;153;153m", "─".repeat(cols.into()));
    let said = [
        "",
        "\x1b[38;2;153;153;153m❯ is the address step out yet?",
        "",
        "● Not yet: in review, one remark is left.",
        "",
        "\x1b[38;2;153;153;153m❯ what did you tell the coupon session?",
        "",
        "● That a refund gives back what was paid,",
        "  not the coupon.",
    ];
    let mut out = "\x1b[2J\x1b[H".to_owned();
    for (i, l) in said.iter().enumerate() {
        out += &format!("\x1b[{};1H\x1b[0m{l}", i + 1);
    }
    let low = rows - 3;
    out += &format!("\x1b[{low};1H{grey}{rule}\r\n❯\r\n{rule}\r\n");
    out += &format!(
        "  auto mode on · 31% of its context used\x1b[0m\x1b[{};3H",
        low + 1
    );
    out.into_bytes()
}

fn said(text: &str, ago: u64) -> Value {
    json!({"text": text, "at": NOW - ago, "source": "pressed"})
}

/// Pictures 11 to 13, and what they don't show.
fn levels_shots(s: &mut Shots) {
    use super::levels::{at, change, decided, rule_change, shop};
    use crate::fleet::list::levels::{Area, Level};
    let key = Key::Change(1);
    for (w, h, tag) in [(104, 36, ""), (80, 24, "-80"), (56, 24, "-narrow")] {
        let mut l = shop(&["Q2", "Q7"]);
        decided(&mut l);
        l["changes"]["C1"] = change();
        l["about"]["moves"] = json!([]);
        l["decisions"].as_object_mut().unwrap().remove("D1");
        let fleet = less(&["Q2", "Q7"]).1;
        let mut p = open(&l, fleet.clone(), (w, h));
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Question(key.clone()));
        s.take(&format!("11{tag}"), "Closed", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("11{tag}"), "Open", &mut p);
        for _ in 0..3 {
            p.quick(KeyCode::Down);
        }
        p.key(KeyCode::Char('1'));
        s.take(&format!("11{tag}"), "You press 1", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("12{tag}"), "In the first 10 seconds", &mut p);
        l["rev"] = json!(6);
        l["changes"]["C1"]["verdict"] =
            json!({"said": "yes", "at": NOW, "digest": "", "view": "me"});
        l["about"]["moves"] = json!([
            {"area": "release", "from": "ask", "to": "some", "at": NOW, "by": "yes", "change": 1}]);
        p.app.lists.held.clear();
        p.come(&l);
        s.take(&format!("12{tag}"), "Right after", &mut p);

        let mut l = shop(&[]);
        l["about"]["moves"] = json!([
            {"area": "merge", "from": "ask", "to": "some", "at": NOW - 28 * DAY, "by": "owner"}]);
        l["changes"]["C1"] = rule_change();
        let mut p = open(&l, fleet.clone(), (w, h));
        at(&mut p, Spot::Question(key.clone()));
        p.key(KeyCode::Enter);
        s.take(&format!("11{tag}"), "A new rule", &mut p);

        let mut l = shop(&[]);
        decided(&mut l);
        let mut p = open(&l, fleet.clone(), (w, h));
        at(&mut p, Spot::Fold(Fold::Decided));
        p.key(KeyCode::Enter);
        p.quick(KeyCode::Down);
        s.take(&format!("12{tag}"), "The next day", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("12{tag}"), "One opened", &mut p);
        p.quick(KeyCode::Down);
        p.key(KeyCode::Enter);
        s.take(&format!("12{tag}"), "Undo it…", &mut p);
        let mut undone = l.clone();
        undone["decisions"]["D1"]["undone_at"] = json!(NOW - HOUR);
        undone["about"]["moves"][1] = json!({"area": "release", "from": "some", "to": "ask",
            "at": NOW - HOUR, "by": "undone", "decision": 1});
        s.take(
            &format!("12{tag}"),
            "By itself it only ever goes back to asking",
            &mut open(&undone, fleet.clone(), (w, h)),
        );

        let mut p = open(&l, fleet.clone(), (w, h));
        at(&mut p, Spot::Decides);
        s.take(&format!("06{tag}"), "The line that leads there", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("13{tag}"), "What it decides", &mut p);
        p.key(KeyCode::Enter);
        p.quick(KeyCode::Down);
        s.take(&format!("13{tag}"), "Merging opened", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("13{tag}"), "Change the level…", &mut p);
        at(&mut p, Spot::Area(Area::Money));
        p.key(KeyCode::Enter);
        p.quick(KeyCode::Down);
        p.key(KeyCode::Enter);
        p.key(KeyCode::Down);
        assert_eq!(p.page().at, Spot::Level(Area::Money, Level::All));
        s.take(&format!("13{tag}"), "Spending money", &mut p);

        let mut l = shop(&["Q2"]);
        l["decisions"]["D9"] = json!({
            "what": "Delete the 340 test orders", "why": "none was paid, and they distort the figures",
            "areas": {"irreversible": "all"}, "at": NOW - HOUR, "not_before": NOW + 23 * HOUR});
        let mut p = open(&l, fleet, (w, h));
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Decision(9));
        p.key(KeyCode::Enter);
        s.take(
            &format!("new{tag}"),
            "What can't be undone, a day before",
            &mut p,
        );
    }
}

/// Pictures 15 to 20.
fn scripts_shots(s: &mut Shots) {
    use super::levels::at;
    use super::scripts::*;
    let refused = || {
        anyhow::Error::from(retry::Refused {
            status: reqwest::StatusCode::CONFLICT,
            retry_after: None,
            message: "C1 isn't just what you were shown".into(),
            code: None,
        })
    };
    for (w, h, tag) in [(104, 36, ""), (80, 24, "-80"), (56, 24, "-narrow")] {
        let size = (w, h);
        let mut l = steps(&["Q2"]);
        let mut p = asked(&mut l, proposal("announced", NEWS), size);
        p.key(KeyCode::Esc);
        s.take(&format!("15{tag}"), "Closed", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("15{tag}"), "Open", &mut p);
        at(&mut p, Spot::Wrote(1));
        p.key(KeyCode::Enter);
        s.take(&format!("15{tag}"), "Who wrote it", &mut p);

        let (a, b) = (
            live("a.shop.example b.shop.example"),
            live("a.shop.example b.shop.example c.shop.example"),
        );
        let mut c = proposal("live", &a);
        c["reading"] = doubt(&a);
        let mut p = asked(&mut steps(&["Q2"]), c, size);
        s.take(&format!("16{tag}"), "A long script", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("16{tag}"), "Enter: the whole window", &mut p);
        while !p.screen().contains("That was all of it.") {
            p.key(KeyCode::PageDown);
        }
        s.take(&format!("16{tag}"), "Its end", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("16{tag}"), "Back in the frame", &mut p);

        let mut l = steps(&["Q2"]);
        approved(&mut l, "live", &a, 70, 13 * DAY);
        let mut c = proposal("live", &b);
        c["what"]["before"] = json!(a);
        c["what"]["does"] = json!("Asks the third server, too.");
        c["why"] = json!("The shop has a third server now, and the script asks only two.");
        c["reading"] = doubt(&b);
        let mut p = asked(&mut l, c, size);
        s.take(&format!("17{tag}"), "Another script for a step", &mut p);

        let mut l = steps(&["Q2"]);
        let mut p = asked(&mut l, proposal("announced", NEWS), size);
        replaced(&mut l, &blog());
        l["rev"] = json!(6);
        p.come(&l);
        s.take(&format!("17{tag}"), "It changes while it is open", &mut p);
        p.key(KeyCode::Enter);
        s.take(&format!("17{tag}"), "What is new", &mut p);

        if tag.is_empty() {
            let mut l = steps(&["Q2"]);
            let mut p = asked(&mut l, proposal("announced", NEWS), size);
            p.key(KeyCode::Char('1'));
            p.key(KeyCode::Enter);
            p.now += HOLD_FOR_GOOD;
            let sent = p.app.answers_due(p.now, false, false).remove(0);
            replaced(&mut l, &blog());
            l["rev"] = json!(6);
            p.come(&l);
            let now = p.now;
            p.app.answer_sent(&sent, Err(refused()), now);
            l["rev"] = json!(7);
            p.come(&l);
            s.take("17", "Your yes came in the same moment", &mut p);
        }

        let mut l = steps(&["Q2"]);
        let c = more_steps(&l);
        let mut p = asked(&mut l, c, size);
        s.take(&format!("18{tag}"), "Steps", &mut p);

        let mut l = steps(&["Q2"]);
        approved(&mut l, "live", &a, 70, 13 * DAY);
        let mut p = asked(&mut l, proposal("announced", NEWS), size);
        at(&mut p, Spot::Script(1));
        if p.key(KeyCode::Enter) == Action::None && p.page().scripts.reader.is_some() {
            while !p.screen().contains("That was all of it.") {
                p.key(KeyCode::PageDown);
            }
            p.key(KeyCode::Enter);
        }
        p.key(KeyCode::Char('1'));
        p.key(KeyCode::Enter);
        s.take(&format!("19{tag}"), "In the first 10 seconds", &mut p);
        p.app.lists.held.clear();
        l["changes"]["C1"]["verdict"] =
            json!({"said": "yes", "at": NOW, "digest": "", "view": "me"});
        approved(&mut l, "announced", NEWS, 1, 0);
        l["rev"] = json!(6);
        p.come(&l);
        s.take(&format!("19{tag}"), "Right after", &mut p);
        let mut p = open(&l, less(&["Q2"]).1, (w, 44));
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Ways);
        s.take(
            &format!("19{tag}"),
            "Later: the line that leads there",
            &mut p,
        );
        p.size = size;
        p.key(KeyCode::Enter);
        p.key(KeyCode::Enter);
        s.take(&format!("19{tag}"), "How work gets done here", &mut p);

        let mut c = proposal("announced", NEWS);
        c.as_object_mut().unwrap().remove("reading");
        let mut p = asked(&mut steps(&["Q2"]), c.clone(), size);
        s.take(&format!("20{tag}"), "Nothing has checked it", &mut p);
        c["at"] = json!(NOW - MINUTE);
        let mut p = asked(&mut steps(&["Q2"]), c, size);
        s.take(&format!("20{tag}"), "It is being read", &mut p);
    }
}

#[test]
#[ignore = "writes pictures: see above"]
fn shots() {
    let Ok(folder) = std::env::var("PAGE_SHOTS") else {
        return;
    };
    let mut s = Shots(Vec::new());
    let wide = 104;

    s.take("01", "104 columns", &mut Page_::open(&day(), (wide, 50)));

    let (mut l, f) = less(&["Q1", "Q2"]);
    l["about"]["left_at"] = json!(NOW - 5 * HOUR);
    let mut m = said("can people pick a saturday?", 6 * HOUR);
    m["sorted_at"] = json!(NOW - 4 * HOUR);
    m["left_out"] = json!([{"quote": "can people pick a saturday?", "why":
        "Not today: the delivery service has it for 2 € more per parcel, but it is off in your \
         contract. It takes a mail to them."}]);
    l["messages"]["M2"] = m;
    let mut m = said("why do some orders have no phone number?", 6 * HOUR);
    m["sorted_at"] = json!(NOW - 3 * HOUR);
    m["left_out"] = json!([{"quote": "why do some orders have no phone number?", "why":
        "The field is optional since May. 1 in 12 leaves it empty."}]);
    l["messages"]["M3"] = m;
    let mut p = open(&l, f, (wide, 32));
    p.quick(KeyCode::Esc);
    s.take("02", "Back after five hours", &mut p);

    let four = ["Q1", "Q2", "Q3", "Q4"];
    for (w, h, tag) in [(wide, 30, "03"), (56, 24, "03-narrow")] {
        let (l, f) = less(&four);
        let mut p = open(&l, f.clone(), (w, h));
        p.key(KeyCode::Char('1'));
        s.take(tag, "You press 1", &mut p);
        p.key(KeyCode::Enter);
        s.take(tag, "You press enter", &mut p);
        p.quick(KeyCode::Char('2'));
        p.quick(KeyCode::Enter);
        s.take(tag, "Enter again at once", &mut p);
        p.quick(KeyCode::Up);
        p.key(KeyCode::Char('3'));
        p.write("Still empty. Have a look at what's new?");
        s.take(tag, "In my own words", &mut p);
        let (l, f) = less(&["Q4", "Q5"]);
        let mut p = open(&l, f, (w, h));
        s.take(tag, "What can't be undone", &mut p);
        p.key(KeyCode::Char('1'));
        p.key(KeyCode::Enter);
        s.take(tag, "After such an answer", &mut p);
    }

    let wish =
        "the receipt mail should show the delivery day too. and is the address step out yet?";
    for (w, h, tag) in [(wide, 30, "04"), (56, 24, "04-narrow")] {
        let (mut l, f) = less(&["Q2", "Q3"]);
        l["about"]["left_at"] = json!(NOW - MINUTE);
        let mut p = open(&l, f, (w, h));
        p.quick(KeyCode::Esc);
        p.write(wish);
        s.take(tag, "You type", &mut p);
        p.key(KeyCode::Enter);
        l["messages"]["M2"] = said(wish, 0);
        l["rev"] = json!(6);
        let id = p.page().words.said[0].send_id.clone();
        p.app.said_sent("l1", &id, Ok(6), p.now);
        p.come(&l);
        s.take(tag, "Enter: it is on the list", &mut p);
        l["rev"] = json!(7);
        l["messages"]["M2"]["sorted_at"] = json!(NOW);
        l["messages"]["M2"]["left_out"] = json!([{"quote": "is the address step out yet?", "why":
            "Not yet: in review, one remark is left. It goes out with the release after this one."}]);
        let mut r = on(
            request(
                "Receipt mail shows the delivery day",
                &["planned"],
                "a session started",
                0,
            ),
            "sale",
        );
        r["from"] = json!(2);
        r["words"] = json!("the receipt mail should show the delivery day too.");
        l["requests"]["R90"] = r;
        l["messages"]["M3"] = said("why do some orders have no phone number?", 0);
        p.come(&l);
        p.size.1 += 6;
        s.take(tag, "A minute later", &mut p);
        let (l, f) = less(&["Q2", "Q3", "Q4"]);
        let mut p = open(&l, f, (w, h));
        p.write("the second one, but with a full stop");
        s.take(tag, "You type while a question is open", &mut p);
    }

    for (w, h, tag) in [(wide, 50, "06"), (56, 48, "06-narrow")] {
        let mut l = day();
        let stages = l["about"]["stages"].as_array_mut().unwrap();
        stages.insert(1, json!({"name": "looks", "group": "waiting", "own": true}));
        let coupons = &mut l["requests"]["R8"];
        coupons["passed"]["looks"] = json!({"by": "owner", "proof": "x", "at": NOW - 2 * DAY});
        coupons["line"] = json!("the mail is written, its tests are running");
        coupons["line_at"] = json!(NOW - 2 * HOUR);
        l["requests"]["R35"]["passed"]["planned"]["by"] = json!("session");
        let mut p = Page_::open(&l, (w, h));
        p.quick(KeyCode::Esc);
        p.app.lists.page.as_mut().unwrap().at = Spot::Request(8);
        p.key(KeyCode::Enter);
        p.quick(KeyCode::Down);
        s.take(tag, "One request opened", &mut p);
        for _ in 0..40 {
            p.quick(KeyCode::Down);
        }
        s.take(tag, "To the end", &mut p);
    }

    s.take("07", "80 columns", &mut Page_::open(&day(), (80, 24)));
    s.take("07", "50 columns", &mut Page_::open(&day(), (50, 16)));

    for (w, h, tag) in [(wide, 30, "08"), (56, 30, "08-narrow")] {
        let (mut l, f) = less(&[]);
        for (k, r) in l["requests"].as_object_mut().unwrap() {
            let n: u64 = k[1..].parse().unwrap();
            let stays =
                [8, 9, 13, 18, 19, 20].contains(&n) || r.get("closed_at").is_some() || n > 31;
            if !stays || r.get("own").is_some() {
                r["closed_at"] = json!(NOW - 9 * DAY);
            }
        }
        l["requests"]["R18"]["line"] = json!("after the coupons: they change the same page");
        l["requests"]["R19"]["line"] = json!("after the release");
        let mut p = open(&l, f.clone(), (w, h));
        s.take(tag, "Work goes on without you", &mut p);
        for (_, r) in l["requests"].as_object_mut().unwrap() {
            r["closed_at"] = json!(NOW - DAY);
        }
        s.take(tag, "Everything is done", &mut open(&l, f, (w, 20)));
    }

    let (l, mut f) = less(&["Q2", "Q3", "Q5"]);
    f.sessions[0].offline_since = Some(NOW);
    let mut p = open(&l, f, (wide, 20));
    p.quick(KeyCode::Esc);
    s.take("09", "The assistant's machine is away", &mut p);

    let (l, f) = less(&["Q2", "Q3", "Q5"]);
    let mut p = open(&l, f, (wide, 20));
    p.quick(KeyCode::Esc);
    p.app.pool = Some(crate::fleet::view::pool::Pool {
        runway: crate::fleet::view::pool::Runway::Out {
            until: Some("14:20".into()),
        },
        ..Default::default()
    });
    s.take("09", "Its Claude plan is used up", &mut p);

    let (mut l, f) = less(&["Q1", "Q2", "Q3", "Q5"]);
    let mut p = open(&l, f, (wide, 20));
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Down);
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    let sent = p.app.answers_due(p.now + HOLD, false, false).remove(0);
    p.app
        .answer_sent(&sent, Err(anyhow::anyhow!("no route")), p.now);
    l["rev"] = json!(6);
    let a = &mut l["questions"]["Q1"];
    a["answer"] = json!({"picked": 1, "at": NOW, "source": "typed"});
    a["taken_at"] = json!(NOW);
    let a = &mut l["questions"]["Q5"];
    a["settled_at"] = json!(NOW);
    a["settled"] = json!("the login stays as it is");
    p.come(&l);
    p.quick(KeyCode::Esc);
    s.take(
        "09",
        "One on its way, one answered elsewhere, one that ended",
        &mut p,
    );

    for (w, h, tag) in [(wide, 30, "09"), (56, 24, "09-narrow")] {
        let (l, _) = less(&[]);
        let mut f = able();
        at_prompts(&mut f, "images", &["p1"]);
        let mut p = open(&l, f.clone(), (w, h));
        let mut wants = install("p1");
        wants.asked_before = Some(AskedBefore {
            times: 1,
            allowed_at: Some(NOW - 4 * MINUTE),
        });
        p.read_prompt(wants.clone());
        s.take(tag, "A session wants to run something", &mut p);
        p.key(KeyCode::Down);
        s.take(tag, "↓ picks", &mut p);
        p.key(KeyCode::Down);
        p.write("use the one we have");
        s.take(tag, "Deny, with words", &mut p);
        p.key(KeyCode::Enter);
        s.take(tag, "Just after enter", &mut p);

        let mut f = able();
        at_dialog(
            &mut f,
            "sale",
            "d1",
            "Pick a colour for the sale banner",
            15 * MINUTE,
        );
        of(&mut f, "sale").info.dialog_hook = None;
        let mut p = open(&l, f, (w, h));
        s.take(tag, "One that can't be answered from here", &mut p);

        let mut f = able();
        at_dialog(
            &mut f,
            "sale",
            "d1",
            "Which colour for the sale banner?",
            15 * MINUTE,
        );
        let mut p = open(&l, f.clone(), (w, h));
        p.read(vec![colour()]);
        p.key(KeyCode::Char('2'));
        p.key(KeyCode::Enter);
        s.take(tag, "A session's question, just answered", &mut p);
        of(&mut f, "sale").offline_since = Some(NOW);
        p.app.set_snapshot(f);
        let sent = p.app.answers_due(p.now + HOLD, false, false).remove(0);
        p.app
            .answer_sent(&sent, Err(anyhow::anyhow!("no route")), p.now);
        p.app.lists.held[0].tried = None;
        s.take(tag, "Its machine is away", &mut p);
    }

    let (l, f) = less(&["Q2", "Q3"]);
    let mut p = open(&l, f, (wide, 20));
    p.quick(KeyCode::Esc);
    p.write("the receipt mail should show the delivery day too");
    p.key(KeyCode::Enter);
    let id = p.page().words.said[0].send_id.clone();
    p.app
        .said_sent("l1", &id, Err(anyhow::anyhow!("no route")), p.now);
    s.take("09", "What you typed couldn't be sent", &mut p);

    let (mut l, f) = less(&["Q5"]);
    let q = &mut l["questions"]["Q5"];
    q["text"] = json!("What happens to old accounts when the login changes?");
    q["detail"] = json!(format!(
        "1,204 people have a password and no mail address we know works. The new login sends a code \
         by mail, so they could not get in any more.\n{}",
        "Another line about it.\n".repeat(22)
    ));
    q["options"] = json!([
        {"label": "Keep the password for them",
         "text": "Two ways to log in for about a year. The old one goes when fewer than 50 use it."},
        {"label": "Ask for a new address at the next visit",
         "text": "One way to log in from the start. Whoever has no address calls you."},
    ]);
    (q["pick"], q["why"]) = (json!(1), json!("nobody is locked out"));
    s.take(
        "10",
        "Longer than the window",
        &mut open(&l, f.clone(), (wide, 30)),
    );
    s.take(
        "10-narrow",
        "Longer than the window",
        &mut open(&l, f.clone(), (56, 24)),
    );
    let q = &mut l["questions"]["Q5"];
    q["text"] = json!("Sign in to the delivery service on your laptop?");
    q["detail"] = json!("");
    q["options"] = json!([{"label": "Done"}, {"label": "Not now"}]);
    q["pick"] = json!(null);
    q["run"] = json!({"text": "shipctl login --account shop", "on": "laptop"});
    let mut p = open(&l, f.clone(), (wide, 30));
    p.app.page_copied(5, true, NOW);
    s.take("10", "Something only you can run, copied", &mut p);
    s.take(
        "10-narrow",
        "Something only you can run",
        &mut open(&l, f, (56, 24)),
    );

    for (w, h, tag) in [(wide, 30, "10"), (56, 30, "10-narrow")] {
        let (l, _) = less(&[]);
        let mut f = able();
        at_dialog(&mut f, "sale", "d1", "Which of these?", 8 * MINUTE);
        let mut p = open(&l, f.clone(), (w, h));
        p.read(vec![note()]);
        s.take(tag, "Several choices", &mut p);
        p.key(KeyCode::Char('1'));
        p.key(KeyCode::Char('2'));
        s.take(tag, "1 and 2 are ticked", &mut p);
        let mut p = open(&l, f, (w, h));
        let weeks = ask(
            "How long does it stay up?",
            false,
            &[("A week", ""), ("A month", "")],
        );
        p.read(vec![colour(), note(), weeks]);
        p.key(KeyCode::Char('2'));
        p.key(KeyCode::Enter);
        p.key(KeyCode::Char('1'));
        s.take(tag, "One of several questions", &mut p);
    }

    // What belongs to a session's question (#720).
    for (w, h, tag, says) in [
        (wide, 40, "15", "With the message that belongs to it"),
        (wide, 24, "15", "The same in a lower window"),
        (56, 30, "15-narrow", "In a narrow one"),
    ] {
        let (l, _) = less(&[]);
        let mut f = able();
        at_dialog(&mut f, "sale", "d1", "May the sale", 8 * MINUTE);
        let mut p = open(&l, f, (w, h));
        let (q, its) = super::asked::prices();
        p.read_with(vec![q], vec![its]);
        s.take(tag, says, &mut p);
        if h == 24 {
            p.key(KeyCode::Enter);
            s.take(tag, "After enter on “Show all of it”", &mut p);
        }
        if h == 40 {
            let (l, _) = less(&[]);
            let mut f = able();
            at_dialog(&mut f, "sale", "d1", "May the sale", 8 * MINUTE);
            let mut p = open(&l, f, (w, 26));
            p.read(vec![colour()]);
            s.take(tag, "Where nothing belongs to it", &mut p);
        }
    }

    for (w, h, tag) in [(wide, 18, "05"), (44, 18, "05-narrow")] {
        let (l, f) = less(&["Q2", "Q3"]);
        let p = open(&l, f, (w, h));
        let chat = p.app.chat(&p.app.snap.sessions[0]).unwrap();
        let row = chat.row(w);
        let line = |_: u16| row.clone();
        let mut top = crate::fleet::view::top_row::TopRow::new(&line, h - 1, w);
        let mut out = top.begin();
        out.extend(top.down(&a_chat(w, h - 1)));
        s.0.push((tag.into(), "The chat".into(), terminal(&out, (w, h))));
    }

    levels_shots(&mut s);
    scripts_shots(&mut s);
    for (i, (picture, says, body)) in s.0.iter().enumerate() {
        let file = Path::new(&folder).join(format!("{picture}_{i:02}.html"));
        let page = format!("<h3>{says}</h3><pre>{body}</pre>");
        std::fs::write(file, page).unwrap();
    }
}
