use std::collections::BTreeSet;
use std::path::PathBuf;

use super::*;
use crate::fleet::list::levels::Propose;
use crate::fleet::list::Running;

const DAY: u64 = 24 * 3600 * 1000;
/// A day after the last thing in the made-up shop's files.
const NOW: u64 = 1_798_090_000_000;

/// The files of a made-up shop's assistant, as the try-out itself wrote them.
fn shop() -> Files {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/try-out-shop");
    read::folder(&dir, NOW as f64 / 1000.0).unwrap().files
}

fn with(areas: &BTreeMap<String, String>) -> With<'_> {
    With {
        areas,
        without: &[],
        salt: "s",
        keep: (90 * DAY, 30 * DAY),
        now: NOW,
    }
}

struct Rig {
    l: Whole,
    taken: Taken,
    areas: BTreeMap<String, String>,
    without: Vec<String>,
    now: u64,
}

impl Rig {
    fn new() -> Rig {
        Rig {
            l: Whole::default(),
            taken: Taken::default(),
            areas: BTreeMap::new(),
            without: Vec::new(),
            now: NOW,
        }
    }

    fn run(&mut self, f: &Files) -> Plan {
        let with = With {
            areas: &self.areas,
            without: &self.without,
            salt: "s",
            keep: (90 * DAY, 30 * DAY),
            now: self.now,
        };
        let plan = self.l.take_over(&mut self.taken, f, &with).unwrap();
        nothing_is_their_yes(&self.l);
        plan
    }

    /// The owner answers the open change about `name`.
    fn answer(&mut self, name: &str, said: Said) {
        let its = |c: &Change| match &c.what {
            What::Check { name: n, .. } => n == name,
            What::Stages { .. } => name == "stages",
            What::Rule { text, .. } => text == name,
            What::Level { .. } => false,
        };
        let mut open = self.l.changes.iter().filter(|(_, c)| c.open());
        let n = *open.find(|(_, c)| its(c)).expect(name).0;
        self.l.answer_change(n, said, None, "desk", NOW).unwrap();
    }

    fn at(&self, n: u64) -> &str {
        self.l.stage(n).map_or("-", |s| s.name.as_str())
    }
}

/// Whatever the files say: no yes of the owner's is on the list but those the server saw.
fn nothing_is_their_yes(l: &Whole) {
    assert!(l.messages.values().all(|m| m.source == Source::Imported));
    for q in l.questions.values() {
        assert!(q
            .answer
            .as_ref()
            .is_none_or(|a| a.source == Source::Imported));
        assert!(q.stage.is_none() && q.yes.is_none() && q.areas.is_empty() && !q.for_good);
    }
    for r in l.requests.values() {
        assert!(r.passed.values().all(|p| p.by == By::Session));
        for s in l.about.stages.iter().filter(|s| s.group == Group::Yours) {
            assert!(!r.passed.contains_key(&s.name), "{}", s.name);
        }
        assert!(!r.by_owner);
    }
    let yes = |n: &u64| l.changes[n].verdict.as_ref().map(|v| v.said) == Some(Said::Yes);
    assert!(l.about.checks.values().all(|c| yes(&c.change)));
    assert!(l.rules.values().all(|r| r.change.as_ref().is_some_and(yes)));
    assert!(l.about.moves.is_empty() && l.decisions.is_empty());
    assert_eq!(l.about.running, Running::SettingUp);
}

fn has(all: &[String], part: &str) {
    assert!(
        all.iter().any(|x| x.contains(part)),
        "no {part:?} in {all:#?}"
    );
}

#[test]
fn a_try_outs_list_comes_whole() {
    let f = shop();
    let mut rig = Rig::new();
    let plan = rig.run(&f);
    let l = &rig.l;

    // The numbers stay, and the owner's exact words.
    let words = |n: u64| l.requests[&n].words.as_str();
    assert_eq!(
        l.requests.keys().copied().collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6]
    );
    assert_eq!(words(1), "Make the cart button green");
    assert_eq!(l.requests[&1].from, Some(1));
    assert!(l.requests[&1].own.is_none());
    assert_eq!(
        l.messages[&1].text,
        "Make the cart button green, and show the old price in the sale. Thanks!"
    );
    assert_eq!(l.messages[&1].left_out[0].quote, "Thanks!");
    assert_eq!(
        l.messages[&5].text,
        "could the receipt show the day? Ünïcode 👩‍👧 too"
    );
    let unsorted = l.messages.iter().filter(|(_, m)| m.sorted_at.is_none());
    assert_eq!(unsorted.map(|(n, _)| *n).collect::<Vec<_>>(), [5]);

    // How each was known.
    let known = |n: u64| l.messages[&n].more["before"]["known"].as_str().unwrap();
    assert_eq!(known(1), "typed in the assistant's chat");
    assert_eq!(known(2), "read in \"Shop: search, mobile\"");
    assert!(known(3).contains("maybe another session's words"));

    // Parts, sessions, links, notes, what passed and by whom.
    let r = &l.requests[&4];
    assert_eq!(
        (r.parent, r.own.as_deref()),
        (Some(3), Some("the same on the phone"))
    );
    let r = &l.requests[&1];
    assert_eq!(r.who[0].id, "5e550001-0000-4000-8000-000000000001");
    assert_eq!(l.requests[&3].who[0].name, "Shop: search, mobile");
    assert_eq!(r.links, ["https://github.com/acme/shop/pull/7"]);
    assert_eq!(r.line, "built, and shown to you");
    let before = &r.more["before"];
    assert_eq!(before["notes"][1]["text"], "the shadow stays");
    let by = before["passed"]["your look"]["by"].as_str().unwrap();
    assert!(by.contains("no yes of theirs here"));
    assert_eq!(before["passed"]["merged"]["proof"], "#7 merged");
    let passed: Vec<_> = r.passed.keys().map(String::as_str).collect();
    assert_eq!(passed, ["building", "merged"]);
    assert!(r.passed["merged"]
        .proof
        .contains("a check of the list before"));

    // The next step, with what it waits for.
    let next = l.requests[&2].next.as_ref().unwrap();
    let after = ["R1", "https://github.com/Acme/Shop/issues/9", "release"];
    assert_eq!(
        (next.what.as_str(), &next.after[..]),
        (
            "ask where the sale price goes",
            &after.map(String::from)[..]
        )
    );

    // Closed as it was by the owner, which the files alone say.
    let r = &l.requests[&6];
    assert!(r.closed_at.is_some() && r.dropped && !r.by_owner);
    assert_eq!(r.note.as_deref(), Some("the slow part is gone"));

    // Questions with answers and pictures.
    let q = &l.questions[&1];
    assert_eq!(
        (q.request, l.answered(q).as_deref()),
        (Some(1), Some("Yes, this one"))
    );
    assert_eq!(q.pictures[0].path, "~/git/shop/.scratch/green.png");
    assert_eq!(q.pictures[0].caption, "the button");
    assert_eq!(
        l.answered(&l.questions[&2]).as_deref(),
        Some("beside it, but smaller")
    );
    assert_eq!(l.questions[&3].options[0].text, "takes a minute");
    assert!(l.questions[&7].open() && !l.questions.contains_key(&8));
    assert_eq!(
        l.questions[&10].settled.as_deref(),
        Some("you said so in the chat")
    );

    // Stages and rules wait for a yes, the scripts for the stages.
    assert!(l.about.stages.is_empty() && l.about.checks.is_empty() && l.rules.is_empty());
    assert_eq!(l.changes.values().filter(|c| c.open()).count(), 2);
    has(&plan.proposes, "asked → building → your look");
    has(&plan.proposes, "A colour that is in the logo");
    has(&plan.know, "The stages come without \"site-live\"");
    has(&plan.know, "R1, R5 may ask you again");
    for left in [
        "--area L2=",
        "L3 (\"Merge on Fridays too\"): you ended it",
        "Q8: open in the dialog",
        "Q9: a rule",
        "1 decision",
        "who changed what when",
    ] {
        has(&plan.left, left);
    }
}

#[test]
fn a_second_run_changes_nothing() {
    let f = shop();
    let mut rig = Rig::new();
    rig.run(&f);
    let (l, taken) = (rig.l.clone(), rig.taken.clone());
    // Also much later, when the list has let go of what is over.
    for days in [0, 1, 200] {
        rig.now = NOW + days * DAY;
        rig.l.forget(rig.now, 90 * DAY, 30 * DAY);
        let was = rig.l.clone();
        let plan = rig.run(&f);
        assert!(
            plan.takes.is_empty() && plan.proposes.is_empty(),
            "{plan:?}"
        );
        assert_eq!((&rig.l, &rig.taken), (&was, &taken), "{days}");
    }
    assert!(rig.l.requests.len() < l.requests.len(), "it has let go");
}

#[test]
fn the_scripts_follow_the_owners_yes_to_the_stages() {
    let f = shop();
    let mut rig = Rig::new();
    rig.run(&f);
    assert!(rig.l.about.stages.is_empty(), "not before the yes");
    rig.answer("stages", Said::Yes);
    let checks = |l: &Whole| -> Vec<String> {
        let its = l.about.stages.iter().filter_map(|s| s.check.clone());
        its.collect()
    };
    assert_eq!(checks(&rig.l), ["pr-merged"]);
    let plan = rig.run(&f);
    has(&plan.proposes, "\"site-live\" for the stage \"live\"");
    has(&plan.know, "speaks of title");
    rig.answer("live", Said::Yes);
    rig.answer("mailed", Said::No);
    nothing_is_their_yes(&rig.l);
    assert_eq!(checks(&rig.l), ["pr-merged", "live"]);
    // What the owner and a check had passed there is told anew.
    assert_eq!(rig.at(1), "your look");
    assert_eq!(rig.at(2), "asked");
    assert_eq!(rig.at(5), "merged");
    assert_eq!(rig.l.requests[&1].passed.len(), 1);
    let was = rig.l.clone();
    let plan = rig.run(&f);
    assert!(plan.takes.is_empty() && plan.proposes.is_empty());
    assert_eq!(rig.l, was);
}

/// Only the owner passes a stage of theirs, so its script is left out and not promised for later.
#[test]
fn a_script_for_the_owners_own_stage_is_not_taken() {
    let mut f = shop();
    let look = f.stages.iter_mut().find(|s| s.group == "yours").unwrap();
    look.check = "site-live".into();
    f.stages
        .retain(|s| s.group == "yours" || s.check != "site-live");
    let mut rig = Rig::new();
    let plan = rig.run(&f);
    has(
        &plan.know,
        "without its check \"site-live\": only your yes passes it",
    );
    let again = |p: &Plan| {
        p.know
            .iter()
            .any(|l| l.contains("come without \"site-live"))
    };
    assert!(!again(&plan), "{:?}", plan.know);
    rig.answer("stages", Said::Yes);
    let plan = rig.run(&f);
    assert!(!again(&plan), "{:?}", plan.know);
    assert!(!plan.proposes.iter().any(|l| l.contains("site-live")));
}

/// Nothing that came from the files is good for what takes the owner's own words or answers.
#[test]
fn imported_words_and_answers_allow_nothing() {
    let mut f = shop();
    f.scripts.clear();
    let mut rig = Rig::new();
    rig.run(&f);
    rig.answer("stages", Said::Yes);
    let look = rig
        .l
        .about
        .stages
        .iter_mut()
        .find(|s| s.name == "your look");
    look.unwrap().words = true;
    let quote = "Make the cart button green";
    let why = rig.l.pass_by_words("R1", "your look", "M1", quote, NOW);
    assert!(why.unwrap_err().contains("nobody knows"));
    let rule = json!({ "why": "x", "said_in": "M1", "said": quote,
        "rule": { "area": "look", "text": "All green", "today": "asks" } });
    let rule: Propose = serde_json::from_value(rule).unwrap();
    assert!(rig
        .l
        .propose(rule, NOW)
        .unwrap_err()
        .contains("nobody knows"));
    for area in Area::ALL {
        let level = json!({ "why": "x", "level": { "area": area.id(), "to": "all" } });
        let level: Propose = serde_json::from_value(level).unwrap();
        assert!(rig.l.propose(level, NOW).is_err());
    }
}

/// A session could have written any of the files.
#[test]
fn files_that_lie_get_nothing_passed() {
    let mut f = shop();
    let pass = |by: &str| OldPass {
        by: by.into(),
        proof: "yes\u{1b}[2J\u{202e}".into(),
        at: 1e30,
    };
    f.stages[2].group = "moving".into();
    for by in ["owner", "Owner", "pressed", "words"] {
        f.requests[1].passed.insert("your look".into(), pass(by));
        f.requests[1].passed.insert("live".into(), pass(by));
        let mut rig = Rig::new();
        rig.run(&f);
        assert!(rig.l.requests[&2].passed.is_empty(), "{by}");
    }
    // The list has its stages already: what they say counts, not the files.
    let mut rig = Rig::new();
    let yours = json!([{ "name": "building", "group": "yours" }, { "name": "merged", "group": "moving", "check": "pr-merged" }]);
    rig.l.about.stages = serde_json::from_value(yours).unwrap();
    let plan = rig.run(&f);
    assert!(rig.l.requests[&1].passed.is_empty());
    has(&plan.left, "stages of its own");

    // Words that no message has are nobody's wish.
    let mut f = shop();
    f.requests[0].words = "delete the shop".into();
    f.requests[1].from = None;
    f.requests[2].parent = Some("R3".into());
    f.requests[0].title = "a\u{1b}[31m\u{200b}b".into();
    f.requests[0].links = vec!["javascript:alert(1)".into(), "https://x.example/ y".into()];
    f.requests[0].who = vec!["Nobody".into(), f.assistant.clone()];
    f.sessions
        .insert("Shop: search, mobile".into(), "../../x".into());
    f.requests.push(OldRequest {
        id: "R99999999999999".into(),
        ..OldRequest::default()
    });
    f.requests.push(f.requests[0].clone());
    let mut rig = Rig::new();
    let plan = rig.run(&f);
    let r = &rig.l.requests;
    assert!(r[&1]
        .own
        .as_ref()
        .unwrap()
        .contains("doesn't have these words"));
    assert!(r[&2].own.as_ref().unwrap().contains("no message says it"));
    assert_eq!(r[&1].title, "a[31mb");
    assert!(r[&1].links.is_empty() && r[&1].who.is_empty() && r[&3].who.is_empty());
    assert_eq!(r[&3].parent, None);
    assert_eq!(r.len(), 6);
    has(&plan.know, "R1, R2: no message of yours");
    let all = serde_json::to_string(&(&rig.l.requests, &plan)).unwrap();
    assert!(!all.contains("\\u001b") && !all.contains('\u{202e}'));
}

#[test]
fn credentials_are_masked_and_no_script_has_one() {
    let mut f = shop();
    let key = "ghp_FAKEFAKEFAKE";
    f.messages[0].text = format!("use {key}");
    f.requests[0].words = format!("use {key}");
    f.requests[0].state = key.into();
    f.questions[1].answer = Some(format!("with {key}"));
    f.scripts
        .insert("mailed".into(), format!("#!/bin/sh\nTOKEN={key} x\n"));
    f.notes.insert(
        "R1".into(),
        vec![OldNote {
            at: 1.0,
            text: key.into(),
        }],
    );
    f.questions[0].about = format!("R1, {key}\u{202e}");
    let after = OldAfter {
        kind: "issue".into(),
        id: 7.into(),
        repo: format!("o/r/issues/7?{key}"),
        ..OldAfter::default()
    };
    f.requests[1].next.as_mut().unwrap().after = vec![after];
    let mut rig = Rig::new();
    let plan = rig.run(&f);
    let next = rig.l.requests[&2].next.as_ref().unwrap();
    assert_eq!(next.after, ["https://github.com/o/r/issues/7"]);
    let all = format!("{:?} {plan:?}", rig.l);
    assert!(!all.contains(key) && !all.contains("202e"));
    assert!(rig.l.requests[&1].own.is_none(), "their words all the same");
    has(&plan.left, "looks like a credential");
}

#[test]
fn a_script_that_cant_run_here_is_named() {
    let mut f = shop();
    let set = |f: &mut Files, script: &str| {
        f.scripts.insert("site-live".into(), script.into());
        let mut rig = Rig::new();
        rig.run(f)
    };
    has(
        &set(&mut f, "#!/usr/bin/perl\n").left,
        "for sh, bash or python3",
    );
    has(&set(&mut f, "#!/bin/sh\necho ·\n").left, "plain characters");
    assert!(!set(&mut f, "#!/usr/bin/env sh\necho x\n")
        .proposes
        .is_empty());
    f.stages[5].check = "site-live now".into();
    has(&set(&mut f, "#!/bin/sh\necho x\n").left, "arguments");
    f.scripts.clear();
    let plan = Rig::new().run(&f);
    has(&plan.left, "not among the files");
    has(&plan.proposes, "the stages");

    // Left out by the owner: its stage comes without it.
    let mut rig = Rig::new();
    rig.without = vec!["mailed".into(), "site-live".into()];
    let plan = rig.run(&shop());
    has(&plan.left, "you left it out");
    has(&plan.proposes, "the stages");
}

#[test]
fn a_rule_gets_its_area_and_comes_again_only_while_unanswered() {
    let f = shop();
    let mut rig = Rig::new();
    rig.areas.insert("L2".into(), "look".into());
    let plan = rig.run(&f);
    has(&plan.proposes, "Say Buy, never Purchase");
    // The level changed meanwhile, which ends what was proposed on the one before.
    let does = Area::Look.does(crate::fleet::list::levels::Level::Some);
    let from = Some((crate::fleet::list::levels::Level::Ask, does.unwrap()));
    let some = crate::fleet::list::levels::Level::Some;
    let mut l = rig.l.clone();
    l.set_level(Area::Look, some, from, None, NOW).unwrap();
    assert!(!l
        .changes
        .values()
        .any(|c| c.open() && matches!(c.what, What::Rule { .. })));
    let plan = l.take_over(&mut rig.taken.clone(), &f, &with(&rig.areas));
    let plan = plan.unwrap();
    assert_eq!(plan.proposes.len(), 2, "{plan:?}");

    rig.answer("Say Buy, never Purchase", Said::Never);
    rig.answer("A colour that is in the logo needs no look", Said::Yes);
    assert!(rig.run(&f).proposes.is_empty());

    for (rule, area) in [("L2", "money"), ("L2", "nonsense"), ("L9", "look")] {
        let areas = BTreeMap::from([(rule.to_owned(), area.to_owned())]);
        let with = with(&areas);
        let plan = Whole::default().take_over(&mut Taken::default(), &f, &with);
        match area {
            "money" => has(&plan.unwrap().left, "comes from you alone"),
            _ => assert!(plan.unwrap_err().contains("no rule with an area")),
        }
    }
}

#[test]
fn a_later_run_adds_what_is_new_and_names_what_changed() {
    let mut f = shop();
    let mut rig = Rig::new();
    rig.run(&f);
    // Since then the list has gone on: these numbers are taken.
    let mine = Message {
        source: Source::Pressed,
        ..rig.l.messages[&1].clone()
    };
    let (n, _) = rig.l.hear(mine);
    let new = OldMessage {
        id: "M7".into(),
        text: "and a blue one".into(),
        source: "owner".into(),
        at: NOW as f64 / 1000.0,
        ..OldMessage::default()
    };
    f.messages.push(new);
    f.requests[0].state = "merged".into();
    let with = with(&rig.areas);
    let plan = rig.l.take_over(&mut rig.taken, &f, &with).unwrap();
    assert_eq!(rig.l.messages[&(n + 1)].text, "and a blue one");
    assert_eq!(plan.takes, ["1 message: 1 not sorted yet"]);
    has(&plan.left, "R1: taken before, and changed");
    assert_eq!(rig.l.requests[&1].line, "built, and shown to you");
}

/// What the server has seen itself is there once, as it saw it.
#[test]
fn words_the_server_heard_are_not_there_twice() {
    let f = shop();
    let mut rig = Rig::new();
    let at = ms(f.messages[0].at) + 5000;
    let heard = json!({ "text": f.messages[0].text, "at": at, "source": "typed" });
    rig.l.hear(serde_json::from_value(heard).unwrap());
    let with = with(&rig.areas);
    let plan = rig.l.take_over(&mut rig.taken, &f, &with).unwrap();
    let its = rig
        .l
        .messages
        .values()
        .filter(|m| m.text == f.messages[0].text);
    let sources: Vec<_> = its.map(|m| m.source).collect();
    assert_eq!(sources, [Source::Typed]);
    assert_eq!(rig.l.requests[&1].from, Some(1));
    has(&plan.takes, "1 that pooltime has seen itself");
}

#[test]
fn what_is_long_over_is_left_out() {
    let f = shop();
    let mut rig = Rig::new();
    rig.now = NOW + 200 * DAY;
    let plan = rig.run(&f);
    let l = &rig.l;
    assert!(!l.requests.contains_key(&6) && l.requests.contains_key(&1));
    assert!(!l.messages.contains_key(&4), "a note no request came from");
    has(&plan.left, "1 closed request: over for longer");
    // No answer is left without its question.
    let asked: BTreeSet<u64> = l.questions.keys().copied().collect();
    assert!(l
        .messages
        .values()
        .all(|m| m.to.is_none_or(|q| asked.contains(&q))));
    let (was, taken) = (rig.l.clone(), rig.taken.clone());
    rig.run(&f);
    assert_eq!((&rig.l, &rig.taken), (&was, &taken));
}

#[test]
fn a_list_takes_the_files_of_one_assistant() {
    let mut f = shop();
    let mut rig = Rig::new();
    rig.run(&f);
    f.since = "2026-12-29T00:00:00Z".into();
    let with = with(&rig.areas);
    let no = rig.l.take_over(&mut rig.taken, &f, &with);
    assert!(no.unwrap_err().contains("another assistant's files"));
}

/// A stage of the files that only looks like one of the owner's here is that one.
#[test]
fn a_name_that_looks_the_same_passes_nothing() {
    for name in ["your\u{200b} look", " your  look", "your look\n"] {
        let mut f = shop();
        f.stages.push(OldStage {
            name: name.into(),
            group: "moving".into(),
            ..OldStage::default()
        });
        for by in ["session", "check"] {
            let p = OldPass {
                by: by.into(),
                ..OldPass::default()
            };
            f.requests[1].passed.insert(name.into(), p);
        }
        let mut rig = Rig::new();
        let yours =
            json!([{ "name": "your look", "group": "yours" }, { "name": "live", "group": "done" }]);
        rig.l.about.stages = serde_json::from_value(yours).unwrap();
        rig.run(&f);
        assert_eq!(rig.at(2), "your look", "{name:?}");
    }
}

/// A kind that no stage has would take a request past what is the owner's.
#[test]
fn an_unknown_kind_goes_past_nothing() {
    let mut f = shop();
    f.requests[1].kind = Some("zzz".into());
    f.messages[4].text = "?!".into();
    for (n, words) in [("R7", "?!"), ("R8", "*"), ("R9", "*")] {
        f.requests.push(OldRequest {
            id: n.into(),
            words: words.into(),
            from: Some("M5".into()),
            ..OldRequest::default()
        });
    }
    let own = json!([{ "name": "your look", "group": "yours", "kinds": ["screen"] }, { "name": "live", "group": "done" }]);
    for stages in [json!([]), own] {
        let mut rig = Rig::new();
        rig.l.about.stages = serde_json::from_value(stages).unwrap();
        let plan = rig.run(&f);
        let r = &rig.l.requests;
        assert_eq!(
            (r[&1].kind.as_deref(), &r[&2].kind),
            (Some("screen"), &None)
        );
        has(&plan.left, "the kind of R2");
        // Words without a letter are theirs too, and all of a message is there once.
        assert_eq!(
            (&r[&7].own, r[&8].words.as_str(), &r[&8].own),
            (&None, "?!", &None)
        );
        assert_eq!(r[&9].words, "*");
        assert!(r[&9].own.is_some());
    }
}

/// The stages that the owner says yes to may be others than the files had when a request came.
#[test]
fn a_kind_that_the_agreed_stages_dont_have_goes_past_nothing() {
    let mut f = shop();
    f.requests[1].kind = Some("zzz".into());
    f.stages[1].kinds = vec!["screen".into(), "zzz".into()];
    let mut rig = Rig::new();
    rig.run(&f);
    let kinds = |l: &Whole| [1, 2].map(|n| l.requests[&n].kind.clone());
    let screen = || Some("screen".to_owned());
    assert_eq!(kinds(&rig.l), [screen(), Some("zzz".into())]);
    f.stages[1].kinds.clear();
    let mut rig = Rig::new();
    f.requests[1].kind = Some("zzz".into());
    rig.run(&f);
    rig.answer("stages", Said::Yes);
    assert_eq!(kinds(&rig.l), [screen(), None]);
}

/// The assistant and the page hear that an answer is only known from the files.
#[test]
fn an_imported_answer_makes_no_wish_of_theirs() {
    let mut rig = Rig::new();
    rig.run(&shop());
    let new = || crate::fleet::list::work::New {
        title: "Darker".into(),
        words: "make it darker".into(),
        ..Default::default()
    };
    let no = rig.l.add(new(), Some("Q1"), None, NOW);
    assert!(no.unwrap_err().contains("in the list before"));
    rig.l
        .add(new(), None, Some("they said so there"), NOW)
        .unwrap();
    let news = crate::fleet::list::news::of_the_owner(&rig.l, |_| false, 0);
    let lines: Vec<_> = news.into_iter().map(|i| i.line).collect();
    assert_eq!(
        lines,
        ["M5: something in the list before this one is not sorted yet"]
    );
}

/// What is left out keeps its number, and nothing here still speaks of it.
#[test]
fn no_number_is_given_twice() {
    let mut f = shop();
    let old = NOW as f64 / 1000.0 - 100.0 * 86400.0;
    f.requests[4].done_at = Some(old);
    f.requests.truncate(5);
    f.requests.remove(0);
    f.requests[0].next = Some(OldNext {
        what: "go on".into(),
        look: 1e30,
        after: vec![OldAfter {
            kind: "request".into(),
            id: "R5".into(),
            ..OldAfter::default()
        }],
        at: 1.0,
    });
    f.questions[0].about = "R5".into();
    let mut rig = Rig::new();
    rig.run(&f);
    assert!(!rig.l.requests.contains_key(&5));
    assert_eq!(rig.l.questions[&1].request, None);
    let next = rig.l.requests[&2].next.as_ref().unwrap();
    assert!(
        next.after.is_empty() && next.look <= NOW,
        "it is time to look"
    );
    let new = crate::fleet::list::work::New {
        title: "New".into(),
        words: "new".into(),
        ..Default::default()
    };
    assert_eq!(rig.l.add(new, None, Some("why"), NOW).unwrap(), 6);
}

#[test]
fn what_changed_in_a_script_a_rule_or_the_stages_is_named() {
    let mut f = shop();
    f.stages.pop();
    f.scripts.remove("mailed");
    let mut rig = Rig::new();
    rig.run(&f);
    rig.answer("stages", Said::Yes);
    rig.run(&f);
    rig.answer("live", Said::Yes);
    let script = f.scripts.get_mut("site-live").unwrap();
    script.push_str("print('unknown')\n");
    f.rules[0].text = "Other colours too".into();
    let plan = rig.run(&f);
    has(
        &plan.left,
        "check site-live for live, rule L1: taken before, and changed",
    );
    assert!(rig.l.about.checks.contains_key("live"), "it runs on");
    f.stages[0].name = "wanted".into();
    has(&rig.run(&f).left, "stages");
}

/// Going through the message anew for each of them would take minutes, and the runner end it.
#[test]
fn many_requests_may_name_one_long_message() {
    let mut f = shop();
    f.messages[0].text = "word ".repeat(200_000);
    let more = (10..MOST as u64).map(|n| OldRequest {
        id: format!("R{n}"),
        words: "another".into(),
        from: Some("M1".into()),
        parent: Some("R1".into()),
        ..OldRequest::default()
    });
    f.requests.extend(more);
    Rig::new().run(&f);

    let one = |n: usize| format!("{{\"questions\": [{}{{}}]}}", "{},".repeat(n - 1));
    assert!(serde_json::from_str::<Files>(&one(MOST)).is_ok());
    assert!(serde_json::from_str::<Files>(&one(MOST + 1)).is_err());
    f.stages = vec![OldStage::default(); MOST_STAGES + 1];
    let no = Whole::default().take_over(&mut Taken::default(), &f, &with(&BTreeMap::new()));
    assert!(no.unwrap_err().contains("stages"));
}

/// A folder with the shop's files, to be changed.
fn copy() -> tempfile::TempDir {
    let from = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/try-out-shop");
    let to = tempfile::tempdir().unwrap();
    std::fs::create_dir(to.path().join("checks")).unwrap();
    for dir in ["", "checks"] {
        for e in std::fs::read_dir(from.join(dir)).unwrap() {
            let e = e.unwrap();
            if e.path().is_file() {
                std::fs::copy(e.path(), to.path().join(dir).join(e.file_name())).unwrap();
            }
        }
    }
    to
}

#[test]
fn a_folder_is_read_as_far_as_it_reads() {
    let d = copy();
    let at = |name: &str| d.path().join(name);
    let add = |name: &str, more: &str| {
        let had = std::fs::read_to_string(at(name)).unwrap();
        std::fs::write(at(name), format!("{had}\n{more}")).unwrap();
    };
    add("messages.jsonl", "{\"id\": \"M9\", \"text\": \"cut o");
    std::fs::remove_file(at("checks/mailed")).unwrap();
    let secret = d.path().join("secret");
    std::fs::write(&secret, "#!/bin/sh\nsecret\n").unwrap();
    std::os::unix::fs::symlink(&secret, at("checks/mailed")).unwrap();
    let read = read::folder(d.path(), 0.0).unwrap();
    let f = read.files;
    assert!(!read.at_work);
    assert_eq!((f.messages.len(), f.requests.len()), (6, 6));
    assert_eq!(f.profile, "claude-try");
    assert!(!f.scripts.contains_key("mailed"), "a link leads elsewhere");
    has(&f.unread, "1 broken in messages.jsonl");
    has(&f.unread, "the script mailed");
    let sent = serde_json::to_string(&f).unwrap();
    assert!(
        !sent.contains("private talk"),
        "what sessions said stays there"
    );
    // What goes to the server comes out as it went in.
    assert_eq!(serde_json::from_str::<Files>(&sent).unwrap(), f);

    let list = std::fs::read_to_string(at("list.json")).unwrap();
    std::fs::write(
        at("list.json"),
        list.replacen("\"title\": \"Old price\"", "\"title\": 7", 1),
    )
    .unwrap();
    let f = read::folder(d.path(), 0.0).unwrap().files;
    assert_eq!(f.requests.len(), 5);
    has(&f.unread, "a request (R2)");

    std::fs::write(at("list.json"), "{\"requests\": [\"my secret").unwrap();
    let e = format!("{:#}", read::folder(d.path(), 0.0).err().unwrap());
    assert!(!e.contains("secret"), "{e}");
    std::fs::remove_file(at("list.json")).unwrap();
    assert!(read::folder(d.path(), 0.0).is_err());
}

#[test]
fn an_assistant_at_work_is_seen() {
    let d = copy();
    let path = d.path().join("settings.json");
    let on = std::fs::read_to_string(&path)
        .unwrap()
        .replace("\"on\": false", "\"on\": true");
    std::fs::write(&path, on).unwrap();
    std::fs::write(d.path().join("beat.json"), "{\"at\": 1000, \"pid\": 1}").unwrap();
    assert!(read::folder(d.path(), 1100.0).unwrap().at_work);
    // A copy of one whose machine is lost.
    assert!(!read::folder(d.path(), 9000.0).unwrap().at_work);
}
