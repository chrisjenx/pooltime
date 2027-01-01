//! What a session waits for is on the page whole, and answered there.

use super::asked::{able, at_dialog, of};
use super::drawn::shown;
use super::shots::{html, less};
use super::*;
use crate::fleet::proto::{FlagSource, NeedsYou, OpenPlan};

/// The list without questions of its own, with `f`.
fn page(f: Snapshot, size: (u16, u16)) -> Page_ {
    let (l, _) = less(&[]);
    let mut p = shown(&l, f, size);
    p.app.page_begin(p.now);
    p.screen();
    p
}

/// It only wrote what it wants to know; nobody else answers that.
fn in_text(f: &mut Snapshot, name: &str) {
    let i = &mut of(f, name).info;
    (i.state, i.status) = (SessionState::Blocked, Some(SessionStatus::Idle));
    i.needs = Some("answer the question about the pictures".into());
    i.detail = None;
    i.started_at = Some(NOW - 7 * HOUR);
}

fn flagged(f: &mut Snapshot, name: &str, what: &str) {
    let i = &mut of(f, name).info;
    i.needs_you = Some(NeedsYou {
        what: what.into(),
        source: FlagSource::Agent,
        since: NOW - 2 * HOUR,
        ..NeedsYou::default()
    });
}

fn at_a_prompt(f: &mut Snapshot, name: &str) {
    let i = &mut of(f, name).info;
    (i.state, i.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
    i.waiting_for = Some("permission prompt".into());
    i.needs = Some("approve Bash: npm install sharp".into());
    i.started_at = Some(NOW - 40 * MINUTE);
}

fn at_a_plan(f: &mut Snapshot, name: &str) {
    at_a_prompt(f, name);
    of(f, name).info.plan = Some(OpenPlan {
        id: "p1".into(),
        text: "1. Move the addresses to their own table\n2. Show them in the account".into(),
        cut: false,
    });
}

/// `DRAWN=<folder> cargo test --lib page::tests::whole -- --ignored` writes the screens.
#[test]
#[ignore = "writes pictures"]
fn write_them() {
    let Ok(folder) = std::env::var("DRAWN") else {
        return;
    };
    std::fs::create_dir_all(&folder).unwrap();
    type Make = fn(&mut Snapshot);
    let all: [(&str, Make); 5] = [
        ("text", |f| in_text(f, "sale")),
        ("flag", |f| {
            flagged(f, "cart", "Look at the new checkout on your phone")
        }),
        ("prompt", |f| at_a_prompt(f, "images")),
        ("plan", |f| at_a_plan(f, "images")),
        ("dialog", |f| {
            at_dialog(f, "sale", "d1", "Which layout for the cart?", 9 * MINUTE);
            of(f, "sale").info.dialog_hook = None;
        }),
    ];
    for (name, make) in all {
        let mut f = able();
        make(&mut f);
        let mut p = page(f, (80, 30));
        let file = std::path::Path::new(&folder).join(name);
        std::fs::write(file.with_extension("txt"), p.screen()).unwrap();
        std::fs::write(file.with_extension("html"), html(&mut p)).unwrap();
    }
}
