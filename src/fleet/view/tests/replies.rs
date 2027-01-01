//! A reply stays with the session it was begun for ([`super::super::replies`]), and never goes to one
//! that stands at a permission prompt.

use super::super::app::{Action, Pointer};
use super::super::replies::Ended;
use super::super::upgrade::Kept;
use super::*;
use crate::fleet::proto::{capability, server_capability};

fn quiet(name: &str) -> FleetSession {
    let mut s = sess("mini-2", name, SessionState::Working, 60, "works");
    s.info.session_id = name.to_lowercase();
    s.info.job_id = format!("job-{name}");
    s
}

/// `s` at a permission prompt.
fn asks(s: &mut FleetSession) {
    s.info.status = Some(SessionStatus::Waiting);
    s.info.waiting_for = Some("permission prompt".into());
    s.info.prompt_hooks = vec![format!("p-{}", s.info.session_id)];
}

/// Three sessions, one after the other: `cards`, `checkout` and `search`, with the cursor on the first.
fn three() -> App {
    let mut mini = machine("mini-2", "mini-2.local", true);
    mini.capabilities = vec![capability::PROMPT_ANSWERS.into()];
    let mut a = App::new(None);
    a.connected = true;
    a.width = 100;
    a.set_snapshot(Snapshot {
        machines: vec![mini],
        sessions: ["Cards", "Checkout", "Search"].map(quiet).to_vec(),
        server_capabilities: vec![server_capability::PROMPT_ANSWERS.into()],
        ..Snapshot::default()
    });
    a.select(&RowId::Session("cards".into()));
    a
}

fn change(a: &mut App, f: impl Fn(&mut Snapshot)) {
    let mut s = a.snap.clone();
    f(&mut s);
    a.set_snapshot(s);
}

fn prompt_at(a: &mut App, id: &str) {
    change(a, |s| {
        let its = s.sessions.iter_mut().find(|s| s.info.session_id == id);
        asks(its.unwrap());
    });
}

fn key(a: &mut App, code: KeyCode) -> Action {
    a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
}

fn types(a: &mut App, text: &str) {
    for c in text.chars() {
        key(a, KeyCode::Char(c));
    }
}

fn on(a: &App) -> &str {
    a.selected.as_ref().and_then(RowId::session_id).unwrap()
}

/// Go with ↓ or ↑ to the session `id`, in whichever order the list has them.
fn go(a: &mut App, id: &str) {
    for code in [KeyCode::Down, KeyCode::Up] {
        for _ in 0..4 {
            if on(a) != id {
                key(a, code);
            }
        }
    }
    assert_eq!(on(a), id);
}

fn boxed(a: &App) -> Option<&str> {
    a.ask
        .as_ref()
        .filter(|_| a.peek)
        .map(|b| b.session.as_str())
}

#[test]
fn a_reply_does_not_go_along_to_a_session_at_a_prompt() {
    let mut a = three();
    prompt_at(&mut a, "checkout");
    a.select(&RowId::Session("cards".into()));
    types(&mut a, " yes");
    go(&mut a, "checkout");
    assert_eq!(boxed(&a), Some("checkout"));
    assert_eq!(key(&mut a, KeyCode::Enter), Action::None);
    // Still there for the one it was begun for.
    a.select(&RowId::Session("cards".into()));
    key(&mut a, KeyCode::Esc);
    a.select(&RowId::Session("cards".into()));
    key(&mut a, KeyCode::Char(' '));
    assert_eq!((a.peek, a.reply.text.as_str()), (true, "yes"));
    match key(&mut a, KeyCode::Enter) {
        Action::Reply(s, text, _, _) => {
            assert_eq!((on(&a), &*s.info.name, &*text), ("cards", "Cards", "yes"))
        }
        x => panic!("{x:?}"),
    }
}

#[test]
fn each_session_has_its_own_reply_with_its_images() {
    let mut a = three();
    types(&mut a, " one ");
    a.add_image("/one.png".into(), Instant::now());
    go(&mut a, "checkout");
    assert!(a.peek && a.reply.is_empty());
    assert!(screen(&a, 100, 40).contains("❯ reply"));
    types(&mut a, "two ");
    a.add_image("/two.png".into(), Instant::now());
    go(&mut a, "cards");
    let sent = |a: &mut App| match key(a, KeyCode::Enter) {
        Action::Reply(s, text, images, _) => (s.info.session_id, text, images),
        x => panic!("{x:?}"),
    };
    let want = |id: &str, n: &str| {
        let images = vec![(1, format!("/{n}.png").into())];
        (id.to_owned(), format!("{n} [Image #1]"), images)
    };
    assert_eq!(sent(&mut a), want("cards", "one"));
    assert!(a.reply.is_empty(), "sent once");
    go(&mut a, "checkout");
    assert_eq!(sent(&mut a), want("checkout", "two"));
}

/// Space on a session that came to stand at a prompt since its reply was begun.
#[test]
fn a_reply_begun_earlier_makes_way_for_the_prompt_and_comes_back() {
    let mut a = three();
    types(&mut a, " yes");
    a.handle_key(
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
        Instant::now(),
    );
    assert!(!a.peek);
    prompt_at(&mut a, "cards");
    key(&mut a, KeyCode::Char(' '));
    assert_eq!(boxed(&a), Some("cards"));
    assert_eq!(key(&mut a, KeyCode::Enter), Action::None);
    key(&mut a, KeyCode::Esc);
    change(&mut a, |s| {
        s.sessions = ["Cards", "Checkout", "Search"].map(quiet).to_vec()
    });
    key(&mut a, KeyCode::Char(' '));
    assert_eq!((boxed(&a), a.reply.text.as_str()), (None, "yes"));
}

/// The prompt came up while the words were typed: they stay in sight until Enter, which sends nothing.
#[test]
fn enter_sends_nothing_to_a_session_that_came_to_a_prompt_meanwhile() {
    // Also where the prompt can only be answered in the session, and no box takes the reply's place.
    for here in [true, false] {
        let mut a = three();
        types(&mut a, " yes");
        prompt_at(&mut a, "cards");
        if !here {
            change(&mut a, |s| {
                s.sessions
                    .iter_mut()
                    .for_each(|s| s.info.prompt_hooks.clear())
            });
        }
        types(&mut a, "!");
        assert_eq!((boxed(&a), a.reply.text.as_str()), (None, "yes!"));
        for _ in 0..2 {
            assert_eq!(key(&mut a, KeyCode::Enter), Action::None);
            assert_eq!(boxed(&a), here.then_some("cards"));
            assert_eq!(a.reply.text, "yes!");
        }
        let said = &a.status_now(Instant::now()).unwrap().text;
        assert!(said.starts_with("not sent: Cards waits at a permission prompt"));
    }
}

/// The session leaves the list for a moment, and the cursor is put on its neighbour.
#[test]
fn the_list_never_hands_a_reply_on() {
    let mut a = three();
    types(&mut a, " yes");
    let all = a.snap.clone();
    change(&mut a, |s| {
        s.sessions.retain(|s| s.info.session_id != "cards")
    });
    assert_ne!(on(&a), "cards");
    assert!(!a.peek && a.reply.is_empty());
    let said = a.status_now(Instant::now()).unwrap();
    assert!(said.error && said.text.contains("reply"));
    // The rest of the words, typed on without a look, still goes to it, and to nowhere else.
    types(&mut a, " do it");
    a.paste(" now", Instant::now());
    for code in [KeyCode::Enter, KeyCode::Esc] {
        assert_eq!(key(&mut a, code), Action::None);
    }
    assert!(!a.peek && a.input.is_empty() && a.reply.is_empty());
    a.set_snapshot(all);
    assert_eq!(on(&a), "cards");
    let later = Instant::now() + Duration::from_secs(3);
    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE);
    a.handle_key(space, later);
    assert_eq!((a.peek, a.reply.text.as_str()), (true, "yes do it now"));
}

#[test]
fn a_reply_follows_a_session_that_gets_another_id() {
    let renamed = |a: &mut App| {
        change(a, |s| {
            let its = s.sessions.iter_mut().find(|s| s.info.name == "Cards");
            its.unwrap().info.session_id = "cards-2".into();
        });
    };
    // Under the cursor, and kept for later.
    let mut a = three();
    types(&mut a, " yes");
    renamed(&mut a);
    assert_eq!(
        (on(&a), a.peek, a.reply.text.as_str()),
        ("cards-2", true, "yes")
    );
    let mut a = three();
    types(&mut a, " yes");
    go(&mut a, "search");
    renamed(&mut a);
    go(&mut a, "cards-2");
    assert_eq!(a.reply.text, "yes");
}

#[test]
fn opening_another_session_keeps_the_reply() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let mut a = three();
    types(&mut a, " yes");
    let down = MouseEventKind::Down(MouseButton::Left);
    let at = Pointer::Row(RowId::Session("search".into()));
    assert!(matches!(
        a.handle_mouse(down, at, Instant::now()),
        Action::Attach(_)
    ));
    key(&mut a, KeyCode::Char(' '));
    assert!(a.peek && a.reply.is_empty());
    go(&mut a, "cards");
    assert_eq!(a.reply.text, "yes");
}

#[test]
fn replies_go_over_to_a_newer_version() {
    let mut a = three();
    types(&mut a, " one");
    go(&mut a, "checkout");
    types(&mut a, "two");
    a.peek = false;
    assert!(a.settled(Instant::now()));
    let kept: Kept = serde_json::from_str(&serde_json::to_string(&a.kept()).unwrap()).unwrap();
    let mut b = App::new(None);
    b.restore(kept);
    b.connected = true;
    b.set_snapshot(a.snap.clone());
    key(&mut b, KeyCode::Char(' '));
    assert_eq!((on(&b), b.reply.text.as_str()), ("checkout", "two"));
    go(&mut b, "cards");
    assert_eq!(b.reply.text, "one");
}

/// Not only a new list moves the cursor.
#[test]
fn whatever_moves_the_cursor_takes_no_reply_along() {
    let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let alt_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);
    type Do<'a> = &'a dyn Fn(&mut App);
    let ctrl_t = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    let ways: [(&str, Do, Do); 5] = [
        (
            "a removal that is refused",
            &|a| {
                a.handle_key(ctrl_x, Instant::now());
                a.handle_key(ctrl_x, Instant::now());
            },
            &|a| a.change_refused([&"cards".to_owned()], "no".into(), Instant::now()),
        ),
        ("a session that opens by itself", &|_| {}, &|a| {
            a.select(&RowId::Session("search".into()));
            a.reply_left(Instant::now());
        }),
        ("one that nobody told of", &|_| {}, &|a| {
            a.select(&RowId::Session("search".into()));
        }),
        (
            "a pin, with those folded",
            &|a| {
                let pinned = super::super::model::Group::Pinned;
                a.collapsed
                    .insert(super::super::model::GroupKey::State(pinned));
            },
            &|a| {
                a.handle_key(ctrl_t, Instant::now());
            },
        ),
        (
            "a tag",
            &|a| {
                change(a, |s| {
                    let can = server_capability::AUTOMATED;
                    s.server_capabilities.push(can.into());
                })
            },
            &|a| {
                a.handle_key(alt_a, Instant::now());
            },
        ),
    ];
    for (what, before, moves) in ways {
        let mut a = three();
        before(&mut a);
        let of = on(&a).to_owned();
        types(&mut a, " yes");
        moves(&mut a);
        assert_ne!(on(&a), of, "{what}");
        types(&mut a, "!");
        assert_eq!(key(&mut a, KeyCode::Enter), Action::None, "{what}");
        assert!(!a.peek && a.input.is_empty(), "{what}");
        let said = &a.status_now(Instant::now()).unwrap().text;
        assert!(
            said.contains("the reply you began is kept"),
            "{what}: {said}"
        );
        assert_eq!(a.replies_kept()[&of].text, "yes!", "{what}");
    }
}

#[test]
fn a_dismissal_that_folds_the_session_away_keeps_its_reply() {
    let mut a = three();
    change(&mut a, |s| {
        s.sessions[0].info.needs_you = Some(crate::fleet::proto::NeedsYou {
            since: NOW - 1000,
            ..Default::default()
        });
        s.sessions[1].info.state = SessionState::Blocked;
    });
    a.select(&RowId::Session("cards".into()));
    a.collapsed.insert(super::super::model::GroupKey::State(
        super::super::model::Group::Working,
    ));
    let now = Instant::now();
    key(&mut a, KeyCode::Char(' '));
    a.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), now);
    types(&mut a, "yes");
    let sent = a.held_due(now + Duration::from_secs(60), true);
    assert_eq!(sent.len(), 1);
    assert_ne!(on(&a), "cards");
    assert!(!a.peek && a.reply.is_empty());
    assert_eq!(a.replies_kept()["cards"].text, "yes");
}

#[test]
fn nothing_is_lost_when_no_session_is_left() {
    let mut a = three();
    types(&mut a, " yes");
    let all = a.snap.clone();
    change(&mut a, |s| s.sessions.clear());
    assert!(!a.peek && a.status_now(Instant::now()).unwrap().error);
    types(&mut a, "!");
    assert!(a.input.is_empty());
    // Back under another id.
    a.set_snapshot(all);
    change(&mut a, |s| s.sessions.clear());
    a.set_snapshot({
        let mut s = three().snap;
        s.sessions[0].info.session_id = "cards-2".into();
        s
    });
    assert_eq!(a.replies_kept()["cards-2"].text, "yes!");
}

/// What Esc took away is still its session's, and comes along to one that has nothing of its own.
#[test]
fn ctrl_y_brings_back_the_sessions_own() {
    let ctrl = |a: &mut App, c| {
        let k = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        a.handle_key(k, Instant::now());
    };
    let mut a = three();
    types(&mut a, " aaa");
    go(&mut a, "checkout");
    types(&mut a, "bbb");
    go(&mut a, "cards");
    key(&mut a, KeyCode::Esc);
    go(&mut a, "checkout");
    go(&mut a, "cards");
    let kept = serde_json::to_string(&a.kept()).unwrap();
    key(&mut a, KeyCode::Char(' '));
    ctrl(&mut a, 'y');
    assert_eq!(a.reply.text, "aaa");
    ctrl(&mut a, 'u');
    go(&mut a, "search");
    ctrl(&mut a, 'y');
    assert_eq!(a.reply.text, "aaa");
    // Also after a restart.
    let mut b = three();
    b.restore(serde_json::from_str(&kept).unwrap());
    b.set_snapshot(a.snap.clone());
    key(&mut b, KeyCode::Char(' '));
    ctrl(&mut b, 'y');
    assert_eq!((on(&b), b.reply.text.as_str()), ("cards", "aaa"));
}

/// Edits and images go on in the reply whose box was closed, too; a click ends that.
#[test]
fn the_rest_of_a_reply_is_edited_as_ever() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let ctrl = |a: &mut App, c| {
        let k = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        a.handle_key(k, Instant::now())
    };
    let dir = tempfile::tempdir().unwrap();
    let shot = dir.path().join("a.png");
    std::fs::write(&shot, "x").unwrap();
    let mut a = three();
    types(&mut a, " yes do itt");
    change(&mut a, |s| {
        s.sessions.retain(|s| s.info.session_id != "cards")
    });
    ctrl(&mut a, 'w');
    types(&mut a, "it now ");
    a.paste(shot.to_str().unwrap(), Instant::now());
    assert_eq!(ctrl(&mut a, 'v'), Action::PasteImage);
    a.add_image("/b.png".into(), Instant::now());
    let kept = a.replies_kept().remove("cards").unwrap();
    assert_eq!(kept.text, "yes do it now [Image #1] [Image #2] ");
    assert_eq!(kept.images, [(1, shot), (2, "/b.png".into())]);
    assert!(!a.peek && a.input.is_empty());
    let down = MouseEventKind::Down(MouseButton::Left);
    a.handle_mouse(down, Pointer::Nothing, Instant::now());
    types(&mut a, "new");
    assert_eq!(a.input.text, "new");
}

#[test]
fn ctrl_y_brings_back_the_right_image() {
    let mut a = three();
    for (id, image) in [("cards", "/a.png"), ("checkout", "/b.png")] {
        go(&mut a, id);
        key(&mut a, KeyCode::Char(' '));
        a.add_image(image.into(), Instant::now());
        key(&mut a, KeyCode::Esc);
    }
    go(&mut a, "search");
    go(&mut a, "checkout");
    key(&mut a, KeyCode::Char(' '));
    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    a.handle_key(y, Instant::now());
    let kept = a.replies_kept().remove("checkout").unwrap();
    assert_eq!(kept.text, "[Image #1] ");
    assert_eq!(kept.images, [(1, "/b.png".into())]);
}

/// Two rows of one job, each with a reply: neither takes the other's place.
#[test]
fn a_reply_is_not_replaced_by_that_of_another_id() {
    let mut a = three();
    change(&mut a, |s| {
        s.sessions[1].info.job_id = s.sessions[0].info.job_id.clone();
    });
    types(&mut a, " one");
    go(&mut a, "checkout");
    types(&mut a, "two");
    go(&mut a, "search");
    change(&mut a, |s| {
        s.sessions.retain(|s| s.info.session_id != "cards")
    });
    let kept = a.replies_kept();
    assert_eq!(kept["cards"].text, "one");
    assert_eq!(kept["checkout"].text, "two");
}

/// What the view's loop does with a reply: it is on its way, under this number.
fn sends(a: &mut App) -> u64 {
    match key(a, KeyCode::Enter) {
        Action::Reply(s, text, images, _) => {
            assert!(a.reply.is_empty());
            a.reply_sent(&s, &text, &images)
        }
        x => panic!("{x:?}"),
    }
}

fn fails(a: &mut App, n: u64) {
    let why = "not sent to Cards: no answer".to_owned();
    a.reply_ended(n, Ended::Back(why), Instant::now());
}

/// The screen that many seconds from now: what is only said for a moment is gone.
fn seen_in(a: &App, later: u64) -> String {
    screen_at(a, Instant::now() + Duration::from_secs(later), 100, 40)
}

#[test]
fn a_reply_that_was_not_delivered_is_back_with_its_images_and_why() {
    let mut a = three();
    types(&mut a, " look ");
    a.add_image("/one.png".into(), Instant::now());
    let n = sends(&mut a);
    assert!(!a.settled(Instant::now()));
    fails(&mut a, n);
    assert_eq!((a.peek, a.reply.text.as_str()), (true, "look [Image #1]"));
    // As long as it stands there, whatever is typed.
    types(&mut a, "!");
    let why = "not sent to Cards: no answer · your reply is kept";
    assert!(seen_in(&a, 60).contains(why), "{}", seen_in(&a, 60));
    go(&mut a, "checkout");
    assert!(!seen_in(&a, 60).contains(why));
    go(&mut a, "cards");
    assert!(seen_in(&a, 60).contains(why));
    // Sent again, with its image.
    match key(&mut a, KeyCode::Enter) {
        Action::Reply(s, text, images, _) => {
            assert_eq!((&*s.info.name, &*text), ("Cards", "look [Image #1]!"));
            assert_eq!(images, [(1, "/one.png".into())]);
            let n = a.reply_sent(&s, &text, &images);
            a.reply_ended(
                n,
                Ended::Arrived("sent to Cards".into(), false),
                Instant::now(),
            );
        }
        x => panic!("{x:?}"),
    }
    assert!(a.reply.is_empty() && a.replies_unsent().is_empty());
    assert!(!seen_in(&a, 60).contains(why));
    // Or thrown away.
    types(&mut a, "again");
    let n = sends(&mut a);
    fails(&mut a, n);
    key(&mut a, KeyCode::Esc);
    assert!(a.reply.is_empty() && a.replies_unsent().is_empty());
    types(&mut a, " new");
    assert!(!seen_in(&a, 60).contains(why));
}

#[test]
fn a_reply_comes_back_to_its_own_session_before_what_was_typed_since() {
    let mut a = three();
    types(&mut a, " one ");
    a.add_image("/one.png".into(), Instant::now());
    let one = sends(&mut a);
    types(&mut a, "two");
    let two = sends(&mut a);
    types(&mut a, "more ");
    a.add_image("/more.png".into(), Instant::now());
    // With the owner at another one by now, and under another id.
    go(&mut a, "search");
    types(&mut a, "else");
    change(&mut a, |s| {
        let its = s.sessions.iter_mut().find(|s| s.info.name == "Cards");
        its.unwrap().info.session_id = "cards-2".into();
    });
    for order in [[one, two], [two, one]] {
        let mut b = App::new(None);
        b.connected = true;
        b.set_snapshot(a.snap.clone());
        b.select(&RowId::Session("cards-2".into()));
        for text in [" one", "two"] {
            types(&mut b, text);
            sends(&mut b);
        }
        types(&mut b, "x");
        key(&mut b, KeyCode::Left);
        order.into_iter().for_each(|n| fails(&mut b, n));
        types(&mut b, "-");
        assert_eq!(b.reply.text, "one\ntwo\n-x", "{order:?}");
    }
    fails(&mut a, two);
    fails(&mut a, one);
    assert_eq!((on(&a), a.reply.text.as_str()), ("search", "else"));
    let kept = a.replies_kept().remove("cards-2").unwrap();
    assert_eq!(kept.text, "one [Image #2]\ntwo\nmore [Image #1] ");
    let images = [(1, "/more.png".into()), (2, "/one.png".into())];
    assert_eq!(kept.images, images);
}

#[test]
fn a_reply_to_a_session_whose_machine_is_away_stays() {
    let mut a = three();
    change(&mut a, |s| s.sessions[0].offline_since = Some(NOW));
    types(&mut a, " yes");
    let sent = key(&mut a, KeyCode::Enter);
    assert!(matches!(sent, Action::Reply(..)));
    let why = super::super::refuse_offline(&sent, &a).unwrap();
    a.refused(sent, why, Instant::now());
    assert_eq!((a.peek, a.reply.text.as_str()), (true, "yes"));
    let said = seen_in(&a, 60);
    assert!(
        said.contains("Cards can be reached again once it is back · your reply is kept"),
        "{said}"
    );
}

/// One that is gone from the list keeps its reply too, and quitting says every one.
#[test]
fn quitting_says_what_was_not_delivered() {
    let mut a = three();
    types(&mut a, " one\u{1b}");
    let n = sends(&mut a);
    change(&mut a, |s| {
        s.sessions.retain(|s| s.info.session_id != "cards")
    });
    fails(&mut a, n);
    a.select(&RowId::Session("checkout".into()));
    types(&mut a, "two");
    sends(&mut a);
    types(&mut a, "only begun");
    assert_eq!(
        a.replies_unsent(),
        [
            "pooltime: not sent to Cards: no answer. You wrote: one",
            "pooltime: no word yet whether Checkout has your reply. You wrote: two",
        ]
    );
}

#[test]
fn why_a_reply_came_back_goes_over_to_a_newer_version() {
    let mut a = three();
    types(&mut a, " one");
    let n = sends(&mut a);
    fails(&mut a, n);
    let kept: Kept = serde_json::from_str(&serde_json::to_string(&a.kept()).unwrap()).unwrap();
    let mut b = App::new(None);
    b.restore(kept);
    b.connected = true;
    b.set_snapshot(a.snap.clone());
    key(&mut b, KeyCode::Char(' '));
    assert_eq!(b.reply.text, "one");
    assert!(seen_in(&b, 60).contains("not sent to Cards: no answer"));
}

#[test]
fn what_came_of_a_reply_is_told_apart() {
    use super::super::reply_end;
    use crate::fleet::claude::{actions::REPLY_QUEUED, reply::REPLY_UNSURE};
    use crate::fleet::proto::{CommandResult, AT_PROMPT};
    use crate::fleet::retry::Refused;
    let said = |e: &str| Ok(("mini-2".to_owned(), CommandResult::err(e)));
    let refused = |status: u16| {
        anyhow::Error::from(Refused {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            retry_after: None,
            message: "no such session".into(),
            code: None,
        })
    };
    let maybe = "Cards may have your reply already: ";
    for (r, want) in [
        (said("it broke"), "not sent to Cards: it broke"),
        (
            said(AT_PROMPT),
            "not sent: a permission prompt came up in Cards",
        ),
        (said(&format!("no answer; {REPLY_UNSURE}")), maybe),
        (Err(refused(404)), "not sent to Cards: no such session"),
        (Err(refused(504)), maybe),
        (
            Err(anyhow::anyhow!("image #1 (/a.png): gone")),
            "not sent to Cards: image #1",
        ),
    ] {
        let Ended::Back(why) = reply_end("Cards", r) else {
            panic!("{want}");
        };
        assert!(why.starts_with(want), "{why}");
    }
    // Its machine has it, and gives it to the session later: never "sent", whether it calls that ok or not.
    for ok in [false, true] {
        let r = CommandResult {
            ok,
            error: Some(format!("{REPLY_QUEUED}: it did not start")),
            ..Default::default()
        };
        let queued = reply_end("Cards", Ok(("mini-2".into(), r)));
        let want = format!("Cards: {REPLY_QUEUED}: it did not start");
        assert_eq!(queued, Ended::Arrived(want, true));
    }
    let ok = CommandResult {
        ok: true,
        ..Default::default()
    };
    let ok = reply_end("Cards", Ok(("mini-2".into(), ok)));
    assert_eq!(ok, Ended::Arrived("sent to Cards".into(), false));
}

#[test]
fn a_reply_that_comes_back_leaves_what_ctrl_y_brings_back_its_image() {
    let ctrl = |a: &mut App, c| {
        let k = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        a.handle_key(k, Instant::now());
    };
    let mut a = three();
    types(&mut a, " one ");
    a.add_image("/a.png".into(), Instant::now());
    let n = sends(&mut a);
    types(&mut a, "two ");
    a.add_image("/b.png".into(), Instant::now());
    ctrl(&mut a, 'u');
    fails(&mut a, n);
    types(&mut a, " ");
    ctrl(&mut a, 'y');
    let kept = a.replies_kept().remove("cards").unwrap();
    assert_eq!(kept.text, "one [Image #2] two [Image #1] ");
    let images = [(1, "/b.png".into()), (2, "/a.png".into())];
    assert_eq!(kept.images, images);
}

/// So that no assistant closes a question that the owner has begun to answer, also once they went on to
/// another session.
#[test]
fn a_dialog_with_a_reply_begun_is_one_the_server_hears_of() {
    let mut a = three();
    let at = |a: &mut App, id: &str, dialog: &str| {
        change(a, |s| {
            let its = s.sessions.iter_mut().find(|s| s.info.session_id == id);
            its.unwrap().info.dialog = Some(dialog.into());
        });
    };
    at(&mut a, "cards", "t1");
    at(&mut a, "search", "t2");
    assert_eq!(a.answers_begun(), [], "only looked at");
    types(&mut a, " blue");
    let cards = ("cards".to_owned(), "t1".to_owned());
    assert_eq!(a.answers_begun(), std::slice::from_ref(&cards));
    go(&mut a, "checkout");
    types(&mut a, "go on");
    assert_eq!(a.answers_begun(), [cards], "that one has no dialog");
}
