use serde_json::json;

use super::super::checks::Fact;
use super::super::levels::Decide;
use super::super::{About, By};
use super::*;

const NOW: u64 = 1_800_000_000_000;

fn page() -> Value {
    json!({
        "how": "your last 5 merged pull requests all went this way",
        "stages": [
            {"name": "asked", "group": "waiting"},
            {"name": "building", "group": "moving"},
            {"name": "merge it", "group": "yours", "area": "merge"},
            {"name": "merged", "group": "done", "check": Fact::Merged.id()},
        ],
        "levels": [
            {"area": "merge", "level": "some", "why": "because you merged your last 14 fixes unchanged"},
            {"area": "release", "level": "ask", "suggests": "all"},
        ],
        "from": "from 12 open issues",
        "found": [{"title": "Coupon can be used twice", "words": "A coupon counts once",
                   "link": "https://github.com/acme/shop/issues/188"}],
    })
}

fn new(v: Value) -> NewPage {
    serde_json::from_value(v).unwrap()
}

fn begun() -> Whole {
    let mut l = Whole {
        about: About {
            title: "Shop".into(),
            ..About::default()
        },
        ..Whole::default()
    };
    l.begin_setup(true, NOW);
    l
}

fn proposed() -> Whole {
    let mut l = begun();
    l.propose_page(new(page()), Vec::new(), NOW + 1).unwrap();
    l
}

fn merges() -> Decide {
    Decide {
        what: "Merged #7, a fix".into(),
        why: "only fixes".into(),
        areas: [("merge".to_owned(), "some".to_owned())].into(),
        undo: Some("revert it".into()),
        ..Decide::default()
    }
}

/// Until the yes nothing of the page holds; with it all of it does.
#[test]
fn only_a_yes_to_the_page_lets_it_work() {
    let mut l = proposed();
    assert!(l.about.stages.is_empty() && l.requests.is_empty() && l.about.moves.is_empty());
    assert_eq!(l.level(Area::Merge), Level::Ask);
    assert!(l.decide(merges(), NOW + 2).is_err(), "before the yes");
    assert!(l.turn(Running::On).is_err(), "not past the page");
    assert_eq!(l.about.running, Running::SettingUp);

    l.approve_page(&[], "phone", NOW + 3).unwrap();
    assert_eq!(l.about.running, Running::On);
    assert_eq!(l.level(Area::Merge), Level::Some);
    assert_eq!(l.level(Area::Release), Level::Ask, "a suggestion is none");
    assert_eq!(l.about.stages.len(), 4);
    let r = &l.requests[&1];
    assert_eq!(r.links, ["https://github.com/acme/shop/issues/188"]);
    assert!(r.own.is_some(), "its own finding, no wish of the owner's");
    assert!(r.passed.values().all(|p| p.by != By::Owner));
    assert_eq!(
        l.about.setup.as_ref().unwrap().goes_on,
        Some(GoesOn::Approved)
    );
    l.decide(merges(), NOW + 4).unwrap();
    assert!(l.approve_page(&[], "phone", NOW + 5).is_err(), "once");
    assert!(l.propose_page(new(page()), Vec::new(), NOW + 5).is_err());
}

/// Whatever it read, it can't propose to decide more than this.
#[test]
fn what_it_may_propose_is_capped() {
    let with = |key: &str, v: Value| {
        let mut p = page();
        p[key] = v;
        begun().propose_page(new(p), Vec::new(), NOW)
    };
    let level = |v: Value| with("levels", json!([v]));
    for a in Area::ALL {
        for l in Level::ALL {
            let done = level(json!({"area": a, "level": l, "why": "they always do"}));
            let may = l == Level::Ask
                || l == Level::Some && matches!(a, Area::Merge | Area::Look | Area::Cleanup);
            assert_eq!(done.is_ok(), may, "{a:?} {l:?}: {done:?}");
        }
    }
    assert!(
        level(json!({"area": "merge", "level": "some"})).is_err(),
        "no why"
    );
    assert!(level(json!({"area": "money", "level": "ask", "suggests": "all"})).is_err());
    assert!(
        level(json!({"area": "merge", "level": "some", "why": "w", "suggests": "some"})).is_err()
    );
    let twice = json!({"area": "merge", "level": "ask"});
    assert!(with("levels", json!([twice, twice])).is_err());
    let own = json!([{"name": "live", "group": "done", "check": "site-up"}]);
    assert!(with("stages", own).is_err(), "a script takes its own yes");
    assert!(
        with("how", json!("fine\u{202e}")).is_err(),
        "nothing hidden"
    );
    let many = json!(vec![json!({"title": "a", "words": "b"}); 6]);
    assert!(with("found", many).is_err());
    let bad = json!([{"title": "a", "words": "b", "link": "javascript:x"}]);
    assert!(with("found", bad).is_err());
}

#[test]
fn the_owner_sets_any_level_on_the_page_as_they_were_shown_it() {
    let all = |a: Area| Chosen {
        area: a,
        level: Level::All,
        does: a.does(Level::All).unwrap().into(),
    };
    let mut l = proposed();
    let wrong = Chosen {
        does: "It asks you.".into(),
        ..all(Area::Release)
    };
    assert!(l.approve_page(&[wrong], "phone", NOW).is_err());
    assert!(l.approve_page(&[all(Area::Money)], "phone", NOW).is_err());
    assert_eq!(l.about.running, Running::SettingUp);
    let lower = Chosen {
        area: Area::Merge,
        level: Level::Ask,
        does: Area::Merge.does(Level::Ask).unwrap().into(),
    };
    l.approve_page(&[all(Area::Release), lower], "phone", NOW)
        .unwrap();
    assert_eq!(l.level(Area::Release), Level::All);
    assert_eq!(l.level(Area::Merge), Level::Ask);
    assert_eq!(l.level(Area::Cleanup), Level::Some);
}

#[test]
fn what_is_wrong_takes_the_page_back_until_there_is_another() {
    let mut l = begun();
    assert!(
        l.page_is_wrong("no", "k0".into(), NOW).is_err(),
        "no page yet"
    );
    let mut l2 = proposed();
    std::mem::swap(&mut l, &mut l2);
    assert!(l
        .page_is_wrong("we ask before merging", "k1".into(), NOW + 5)
        .unwrap());
    assert!(!l
        .page_is_wrong("we ask before merging", "k1".into(), NOW + 6)
        .unwrap());
    assert!(l
        .page_is_wrong("something else", "k1".into(), NOW + 6)
        .is_err());
    assert!(l.page().is_none());
    assert!(
        l.approve_page(&[], "phone", NOW + 7).is_err(),
        "not the old one"
    );
    let unseen = l.propose_page(new(page()), Vec::new(), NOW + 8);
    assert!(unseen.unwrap_err().contains("list_show"));
    l.show_said(NOW + 9);
    l.propose_page(new(page()), Vec::new(), NOW + 10).unwrap();
    assert!(l.messages[&1].sorted_at.is_some());
    l.approve_page(&[], "phone", NOW + 11).unwrap();
}

#[test]
fn it_is_paused_goes_on_and_is_off_for_good() {
    let mut l = proposed();
    assert!(l.turn(Running::Paused).is_err(), "it isn't on yet");
    l.approve_page(&[], "phone", NOW).unwrap();
    l.turn(Running::Paused).unwrap();
    assert_eq!(l.about.setup.as_ref().unwrap().goes_on, None);
    assert!(l.decide(merges(), NOW).is_err());
    l.turn(Running::On).unwrap();
    assert_eq!(
        l.about.setup.as_ref().unwrap().goes_on,
        Some(GoesOn::Resumed)
    );
    l.turn(Running::Off).unwrap();
    for to in [Running::On, Running::Paused, Running::SettingUp] {
        assert!(l.turn(to).is_err(), "{to:?}");
    }
    assert_eq!(l.requests.len(), 1, "its list is kept");

    // Set up again: what the owner had decided stays, whatever it proposes now.
    l.set_level(
        Area::Look,
        Level::Some,
        Some((Level::Ask, Area::Look.does(Level::Some).unwrap())),
        None,
        NOW,
    )
    .unwrap();
    l.begin_setup(false, NOW);
    let mut p = page();
    p["levels"] = json!([{"area": "look", "level": "ask"}]);
    l.propose_page(new(p), Vec::new(), NOW).unwrap();
    let shown = l.page().unwrap();
    let look = &shown["levels"][2];
    assert_eq!(
        (&look["level"], &look["kept"]),
        (&json!("some"), &json!(true))
    );
    l.approve_page(&[], "phone", NOW).unwrap();
    assert_eq!(l.level(Area::Look), Level::Some);
    assert_eq!(l.level(Area::Merge), Level::Some, "from the first yes");
    assert_eq!(l.requests.len(), 1, "found again, there once");
}

/// A page that a newer version wrote has something on it that this one would not show.
#[test]
fn a_page_with_something_unknown_on_it_is_not_read() {
    let l = proposed();
    let mut v = json!(l.about);
    assert!(serde_json::from_value::<About>(v.clone()).is_ok());
    v["setup"]["page"]["also"] = json!("spends money");
    assert!(serde_json::from_value::<About>(v).is_err());
}

#[test]
fn a_stages_name_reads_as_one_name() {
    for bad in [
        "asked → you look",
        "a->b",
        "a ➜ b",
        "\u{2800}",
        "\u{3164}x",
        "…",
        "“b”",
    ] {
        let mut p = page();
        p["stages"][0]["name"] = json!(bad);
        let done = begun().propose_page(new(p), Vec::new(), NOW);
        assert!(done.is_err(), "{bad:?}");
    }
    let mut p = page();
    p["stages"][0]["kinds"] = json!(["fixes; you"]);
    assert!(begun().propose_page(new(p), Vec::new(), NOW).is_err());
    for good in ["merged (squash)", "2 checks pass", "in Prüfung", "確認"] {
        assert!(is_a_name(good), "{good:?}");
    }
}
