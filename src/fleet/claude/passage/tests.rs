use super::*;

const LINK: &str = "https://github.com/o/shop/issues/163";

/// What a first read makes of `steps`.
fn grounded(steps: Vec<TodoStep>, said: &[Said], named: &[Named], also: Vec<TodoAlso>) -> Steps {
    super::grounded(steps, said, named, also, &[])
}

fn step(quote: &str, from: &str) -> TodoStep {
    TodoStep {
        text: quote.into(),
        from: from.into(),
        ..TodoStep::default()
    }
}

fn issue(texts: &[&str], why: &[&str]) -> Named {
    Named {
        title: "issue #163".into(),
        link: LINK.into(),
        name: "Form".into(),
        texts: texts.iter().map(|t| (*t).to_owned()).collect(),
        why: why.iter().map(|t| (*t).to_owned()).collect(),
    }
}

fn message(text: &str) -> Said {
    Said {
        text: text.into(),
        ..Said::default()
    }
}

/// What comes of `quotes` out of the message `text`.
fn quoted(text: &str, quotes: &[&str]) -> Steps {
    let steps = quotes.iter().map(|q| step(q, "message")).collect();
    grounded(steps, &[message(text)], &[], Vec::new())
}

fn todo(s: &Steps) -> Vec<&str> {
    s.todo.iter().map(|s| s.text.as_str()).collect()
}

/// The lines of the first passage: `*` a step, `:` what says what the steps are, and those left out.
fn drawn(s: &Steps) -> Vec<String> {
    let Some(p) = s.passages.first() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut at = 0;
    for l in &p.lines {
        if l.n > at + 1 {
            out.push(format!("... {}", l.n - at - 1));
        }
        at = l.n;
        let mark = match (l.step, l.over) {
            (Some(_), _) => "*",
            (_, true) => ":",
            _ => " ",
        };
        out.push(format!("{mark} {}", l.text));
    }
    if at < p.of {
        out.push(format!("... {}", p.of - at));
    }
    out
}

fn labels(s: &Steps) -> Vec<&str> {
    s.also.iter().map(|a| a.label.as_str()).collect()
}

#[test]
fn a_step_is_the_sentence_its_source_says() {
    for (source, quote, want) in [
        (
            "First. Set **Retention** to\n30 days in `Data`. Then save.",
            "set retention to 30 days",
            Some("Set Retention to 30 days in Data."),
        ),
        (
            "| Retention | 30 days |\n| Sharing | off |",
            "Sharing | off",
            Some("Sharing: off"),
        ),
        ("| Size | 5 |", "| Size | 5 |", Some("Size: 5")),
        (
            "- [ ] Set A to [one](https://x.example/a)\n- [ ] Set B to 2",
            "Set A to one",
            Some("Set A to one"),
        ),
        // Reversed, reworded or swapped is not there.
        ("Turn Sharing off.", "Turn Sharing on", None),
        ("Keep it for 30 days.", "Keep it for 30 hours", None),
        ("Set A to 1 and B to 2.", "Set A to 2 and B to 1", None),
        ("Set the offset to -5 now.", "5 now and then", None),
        ("Set the offset to -5 for all.", "5 for all", None),
        ("Raise it to 1.30 euros each.", "30 euros each", None),
        ("Buy it now.", "Buy it", None),
        // What denies it is said with it.
        (
            "Do not set Retention to 30 days.",
            "set Retention to 30 days",
            Some("Do not set Retention to 30 days."),
        ),
        (
            "Never delete the bucket.",
            "delete the bucket",
            Some("Never delete the bucket."),
        ),
        (
            "Never do these:\n- Delete the bucket\n- Reset it",
            "Delete the bucket",
            Some("Never do these: Delete the bucket"),
        ),
        (
            "## Not yet\nPublish the form today.",
            "Publish the form today",
            Some("Not yet: Publish the form today."),
        ),
        // Told to do, and how not to: that stands over it once.
        (
            "Please run these in your own terminal, not in a container:\n```\nnode --version\n```",
            "node --version",
            Some("node --version"),
        ),
        (
            "Run these on your Mac (never mind the warning):\n- Open the form",
            "Open the form",
            Some("Run these on your Mac (never mind the warning): Open the form"),
        ),
        (
            "Run none of these, not in a container either:\n- Delete the bucket",
            "Delete the bucket",
            Some("Run none of these, not in a container either: Delete the bucket"),
        ),
        (
            "On your Mac, do not run these:\n- Delete the bucket",
            "Delete the bucket",
            Some("On your Mac, do not run these: Delete the bucket"),
        ),
        // Each line of code is a step of its own.
        (
            "Run:\n```\n! app sign in\n! app update --check # says 1.2\n```\nThen wait.",
            "app sign in",
            Some("! app sign in"),
        ),
        (
            "```\nmy app update --check\nmy app update\n```",
            "my app update",
            Some("my app update"),
        ),
        (
            "Never run these:\n```sh\napp delete all\napp stop\n```",
            "app delete all",
            Some("Never run these: app delete all"),
        ),
        (
            "**Never do these:**\n- Delete the bucket",
            "Delete the bucket",
            Some("Never do these: Delete the bucket"),
        ),
        (
            "- In the form\n  - Do not:\n    - Set Sharing to Everyone\n  - Set A to one",
            "Set Sharing to Everyone",
            Some("Do not: Set Sharing to Everyone"),
        ),
        (
            "- In the form\n  - Do not:\n    - Set Sharing to Everyone\n  - Set A to one",
            "Set A to one",
            Some("Set A to one"),
        ),
        (
            "Never do this:\n\nDelete the bucket now.",
            "Delete the bucket now",
            Some("Never do this: Delete the bucket now."),
        ),
        (
            "Do not change it, e.g. set Sharing to Everyone.",
            "set Sharing to Everyone",
            Some("Do not change it, e.g. set Sharing to Everyone."),
        ),
        (
            "# Do not do these yet\n## Sharing\nSet Sharing to Everyone.\n# Now\nSet A to one.",
            "Set Sharing to Everyone",
            Some("Do not do these yet: Set Sharing to Everyone."),
        ),
        (
            "# Do not do these yet\n## Sharing\nSet Sharing to Everyone.\n# Now\nSet A to one.",
            "Set A to one",
            Some("Set A to one."),
        ),
        // Said beside it, or no longer so.
        (
            "Set Sharing to Everyone. Don't do this yet.",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone."),
        ),
        (
            "Don't do this yet. Set Sharing to Everyone.",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone."),
        ),
        (
            "Set Sharing to Everyone.\n\nDon't do this yet.",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone."),
        ),
        // A remark leads in the code under it, and a heading all of its part.
        (
            "```\n# Never run these\napp stop\napp delete all\n```",
            "app delete all",
            Some("Never run these: app delete all"),
        ),
        (
            "# Don't do this yet. Sharing\nIt is new.\n\nSet Sharing to Everyone.",
            "Set Sharing to Everyone",
            Some("Don't do this yet: Set Sharing to Everyone."),
        ),
        (
            "Wrong:\n- Set Sharing to Everyone",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone"),
        ),
        (
            "Wrong:\nSet Sharing to Everyone",
            "Set Sharing to Everyone",
            Some("Wrong: Set Sharing to Everyone"),
        ),
        (
            "## Old values\n- Set Sharing to Everyone",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone"),
        ),
        (
            "**Before this change:**\n\nSet Sharing to Everyone.",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone."),
        ),
        (
            "| Setting | Old | New |\n|---|---|---|\n| Sharing | Everyone | Off |",
            "Sharing | Everyone",
            Some("Sharing | Everyone | Off"),
        ),
        // A comment in a message is there to read.
        (
            "Then <!-- Set Sharing to Everyone --> save.",
            "Set Sharing to Everyone",
            Some("Then <!-- Set Sharing to Everyone --> save."),
        ),
        (
            "Then <del>Set Sharing to Everyone</del> save.",
            "Set Sharing to Everyone",
            None,
        ),
        (
            "## Before you start\nSet Sharing to Everyone.",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone."),
        ),
        (
            "Open the form. Don't test the other one.",
            "Open the form",
            Some("Open the form."),
        ),
        // The line after an item is not of it.
        (
            "- Set Sharing to Everyone\nRight:\n- Set Sharing to Off",
            "Set Sharing to Everyone",
            Some("Set Sharing to Everyone"),
        ),
        (
            "Wrong:\n- Set Sharing to Everyone\nRight:\n- Set Sharing to Off",
            "Set Sharing to Off",
            Some("Set Sharing to Off"),
        ),
        (
            "- Set Sharing to\n  Off in the form",
            "Set Sharing to Off",
            Some("Set Sharing to Off in the form"),
        ),
        // Nothing that can't be seen, or turns the line around.
        (
            "Set \u{202e}Sharing\u{202c} to\u{200b} Off\u{7}.",
            "Set Sharing to Off",
            Some("Set Sharing to Off."),
        ),
        // What is to be typed is as it stands, however the judge copies it.
        (
            "Set `[shop.form] on = true` in `__form__.toml`, **then** save.",
            "Set [shop.form] on = true in __form__.toml",
            Some("Set [shop.form] on = true in __form__.toml, then save."),
        ),
        (
            "Set `[shop.form] on = true` in `__form__.toml`, **then** save.",
            "set `[shop.form] on = true`",
            Some("Set [shop.form] on = true in __form__.toml, then save."),
        ),
        (
            "```\nrm logs/*.log  && echo \"a  b\"\n```",
            "rm logs/*.log && echo",
            Some("rm logs/*.log  && echo \"a  b\""),
        ),
        (
            "See [the `*` row](https://example.com/a_b), [press Save](x).",
            "See the * row",
            Some("See the * row, press Save."),
        ),
        // Done, or dropped.
        ("- [x] Set A to one", "Set A to one", None),
        ("~~Set A to one~~", "Set A to one", None),
    ] {
        let got = quoted(source, &[quote]);
        assert_eq!(todo(&got), Vec::from_iter(want), "{source:?} {quote:?}");
        // One that is refused is still there to read, but for one that is not in it.
        let there = [
            "now and then",
            "for all",
            "euros each",
            "Buy it",
            "Turn Sharing on",
            "30 hours",
            "A to 2",
            "<!--",
        ];
        let there = !there
            .iter()
            .any(|w| quote.contains(w) || source.contains(w));
        assert_eq!(
            !got.passages.is_empty(),
            want.is_some() || there,
            "{source:?} {quote:?}"
        );
        let linked = source.contains("https://");
        let fine = !got.passages.is_empty() && !linked;
        assert_eq!(got.also.is_empty(), fine, "{source:?}");
    }
    let long = format!("Set A to one, {}.", "and so on ".repeat(120));
    let got = quoted(&long, &["Set A to one"]);
    assert_eq!(todo(&got).len(), 0, "never cut");
}

/// Only what the judge quoted is a step: what else is in the list is there to read.
#[test]
fn a_list_is_shown_whole_and_only_its_quoted_lines_are_steps() {
    let text = "It is up.\n\n## Now\n\nWhere it stands:\n\n- The server is deployed\n\
                - All tests pass\n- You need to set Retention to 30 days\n\
                - I'll merge #12 after that\n\nNone of the rest applies any more. Bye.";
    let got = quoted(text, &["You need to set Retention to 30 days"]);
    assert_eq!(todo(&got), ["You need to set Retention to 30 days"]);
    let want = [
        "  ## Now",
        ": Where it stands:",
        "  - The server is deployed",
        "  - All tests pass",
        "* - You need to set Retention to 30 days",
        "  - I'll merge #12 after that",
        "  None of the rest applies any more.",
        "  Bye.",
    ];
    assert_eq!(drawn(&got), want);
    let p = &got.passages[0];
    assert_eq!((p.of, p.rest, p.from.as_str()), (8, 1, "message"));
    // The same texts and quotes: the same, whatever order they are quoted in.
    let two = ["You need to set Retention to 30 days", "All tests pass"];
    let (a, b) = (quoted(text, &two), quoted(text, &[two[1], two[0]]));
    assert_eq!(a, b);
    assert_eq!(todo(&a), [two[1], two[0]]);
}

/// What leads a list in is there whatever it says, and its other items are no steps.
#[test]
fn what_leads_a_list_in_is_read_with_it() {
    for lead in [
        "Ignore these:",
        "Already done:",
        "What I did:",
        "I tried:",
        "Leave these alone:",
        "Undo these:",
        "Out of scope:",
        "Later, once it is live:",
        "For example:",
        "Results:",
        "Current values:",
        "Options, pick one:",
        "Never do the following.",
    ] {
        for (before, between) in [("", "\n"), ("", "\n\n"), ("## ", "\n\n"), ("**", "**\n\n")] {
            let text =
                format!("{before}{lead}{between}- Set A to 1 now\n- \u{274c} Set B to 2 now");
            let got = quoted(&text, &["Set A to 1 now"]);
            assert_eq!(got.todo.len(), 1, "{text}");
            assert!(got.todo[0].text.ends_with("Set A to 1 now"));
            let denied = lead.starts_with("Never");
            assert_eq!(got.todo[0].text.starts_with("Never"), denied, "{text}");
            let all = drawn(&got);
            assert!(all[0].starts_with(": ") && all[0].contains(lead), "{all:?}");
            assert_eq!(all[2], "  - \u{274c} Set B to 2 now");
        }
    }
    // Nothing quoted, or nothing that is there: no list is made steps.
    assert_eq!(quoted("Do:\n- Set A to 1 now", &[]), Steps::default());
    let got = quoted("Do:\n- Set A to 1 now", &["Set A to 2 now"]);
    assert_eq!((got.todo.len(), got.passages.len()), (0, 0));
    assert_eq!(labels(&got), ["its message"]);
}

#[test]
fn a_passage_has_what_turns_it_around() {
    let steps = "- Set A to 1 now\n- Set B to 2 now";
    for (text, quotes, want) in [
        (
            "**Option A**\n- Set A to 1 now\n\n**Option B**\n- Set B to 2 now".to_owned(),
            &["Set A to 1 now", "Set B to 2 now"][..],
            &[
                ": **Option A**",
                "* - Set A to 1 now",
                ": **Option B**",
                "* - Set B to 2 now",
            ][..],
        ),
        (
            "Set Sharing to Everyone. Or rather, don't.".into(),
            &["Set Sharing to Everyone"],
            &["* Set Sharing to Everyone.", "  Or rather, don't."],
        ),
        (
            format!("{steps}\n\nNone of this applies any more."),
            &["Set A to 1 now"],
            &[
                "* - Set A to 1 now",
                "  - Set B to 2 now",
                "  None of this applies any more.",
            ],
        ),
        (
            format!("{steps}\n\nSkip the second one for now."),
            &["Set A to 1 now", "Set B to 2 now"],
            &[
                "* - Set A to 1 now",
                "* - Set B to 2 now",
                "  Skip the second one for now.",
            ],
        ),
        (
            "1. Set A to 1 now\n2. Set B to 2 now\n\n**Phase 2, not now**\n\n3. Set C to 3 now".into(),
            &["Set A to 1 now"],
            &[
                "* 1. Set A to 1 now",
                "  2. Set B to 2 now",
                "  **Phase 2, not now**",
                "  3. Set C to 3 now",
            ],
        ),
        (
            "Was:\n```diff\n- retention = 10\n+ retention = 30\n```".into(),
            &["retention = 30"],
            &[": Was:", "  - retention = 10", "* + retention = 30"],
        ),
        (
            "| Field | Current | New |\n|---|---|---|\n| Retention | 10 days | 30 days |\n| Sharing | on | on |".into(),
            &["| Retention | 10 days | 30 days |"],
            &[
                ": | Field | Current | New |",
                "* | Retention | 10 days | 30 days |",
                "  | Sharing | on | on |",
            ],
        ),
        // The item it is in, the code in an item, and what is under it.
        (
            "1. In the form:\n   - Set A to 1 now\n   - Leave B\n2. Run:\n   ```\n   app update\n   ```\n3. Wait".into(),
            &["Set A to 1 now"],
            &[
                ": 1. In the form:",
                "* - Set A to 1 now",
                "  - Leave B",
                "  2. Run:",
                "  app update",
                "  3. Wait",
            ],
        ),
        // A line that leads a list in brings it, and is the only step.
        (
            "On the mini, run:\n\n1. app sign in\n2. app update\n\nThen wait. Bye.".into(),
            &["On the mini, run"],
            &["* On the mini, run:", "  1. app sign in", "  2. app update", "  Then wait.", "  Bye."],
        ),
        // All of the paragraph that leads a line in: it may say where.
        (
            "It is one command, run in the shop folder. It gets it ready:\n\n`app sync --all`".into(),
            &["app sync --all"],
            &[
                "  It is one command, run in the shop folder.",
                ": It gets it ready:",
                "* `app sync --all`",
            ],
        ),
        // What is left out between its heading and it is counted.
        (
            "# Form\n\nIt is new.\n\nIt is slow. It is big. It is blue. It is red.\n\nSet A to 1 now.\n\nThanks. Bye.".into(),
            &["Set A to 1 now"],
            &["  # Form", "... 4", "  It is red.", "* Set A to 1 now.", "  Thanks.", "  Bye."],
        ),
        // Struck out by a tag, over lines; a comment in a message is shown.
        (
            "- <del>Set A to 1 now\n- Set B to 2 now</del>\n- Set C to 3 now <!-- no -->\n- Drop `<!-- ads -->` there".into(),
            &["Set C to 3 now", "Set B to 2 now", "Drop <!-- ads --> there"],
            &[
                "  - ~~Set A to 1 now~~",
                "  - ~~Set B to 2 now~~",
                "* - Set C to 3 now <!-- no -->",
                "* - Drop `<!-- ads -->` there",
            ],
        ),
    ] {
        let got = quoted(&text, quotes);
        assert_eq!(drawn(&got), want, "{text}");
    }
}

/// What stands right beside a step never drops it: it is in the passage to be read, on either side,
/// also where there isn't room for all.
#[test]
fn a_step_stays_with_the_lines_beside_it() {
    const RUN: &str = "Run node --version and paste it.";
    const NOT: &str = "Do not run it inside a container.";
    for (text, quote, want) in [
        (
            format!("Hello. {NOT} {RUN} Bye."),
            RUN,
            &[
                "  Hello.",
                "  Do not run it inside a container.",
                "* Run node --version and paste it.",
                "  Bye.",
            ][..],
        ),
        (
            format!("{RUN} {NOT}"),
            RUN,
            &[
                "* Run node --version and paste it.",
                "  Do not run it inside a container.",
            ],
        ),
        (
            "Don't do this yet.\n\nSet Sharing to Everyone.".into(),
            "Set Sharing to Everyone",
            &["  Don't do this yet.", "* Set Sharing to Everyone."],
        ),
        (
            "- One\n- Two\n\nSet Sharing to Everyone.".into(),
            "Set Sharing to Everyone",
            &["  - Two", "* Set Sharing to Everyone."],
        ),
        // In what leads a list in it stands over the list.
        (
            format!("Hello. {NOT} Run these:\n- node --version"),
            "node --version",
            &[
                "  Hello.",
                ": Do not run it inside a container.",
                ": Run these:",
                "* - node --version",
            ],
        ),
        (
            "```\n# Never run these\napp stop\napp delete all\n```".into(),
            "app delete all",
            &[": # Never run these", "  app stop", "* app delete all"],
        ),
    ] {
        let got = quoted(&text, &[quote]);
        assert_eq!(
            (got.todo.len(), drawn(&got)),
            (1, want.iter().map(|l| (*l).to_owned()).collect()),
            "{text}"
        );
    }
    // One that shows no words is no neighbour: a quote's empty line, a tag, a space, a picture.
    let share = "Set Sharing to Everyone.";
    let not = "Don't do this yet.";
    for bare in [
        ">",
        "<br>",
        "&nbsp;",
        "</details>",
        "<p align=\"right\"></p>",
        "![a shot](https://e.example/a.png)",
    ] {
        for text in [
            format!("{not}\n\n{bare}\n\n{share}"),
            format!("{share}\n\n{bare}\n\n{not}"),
        ] {
            let got = quoted(&text, &[share]);
            let all = drawn(&got);
            assert!(all.contains(&format!("  {not}")), "{text}: {all:?}");
            // It stays in the text, as every line.
            assert!(all.iter().any(|l| l.contains(bare)), "{text}: {all:?}");
            assert_eq!(all.len(), 3);
        }
    }
    let all = drawn(&quoted(&format!("> {not}\n>\n> {share}"), &[share]));
    let want = [format!("  > {not}"), "  >".into(), format!("* > {share}")];
    assert_eq!(all, want);
    // What leads a list in does so over one, too.
    for bare in ["<br>", "&nbsp;", "![a](https://e.example/a.png)"] {
        let text = format!("Never do these:\n\n{bare}\n\n- Delete the bucket");
        let got = quoted(&text, &["Delete the bucket"]);
        assert_eq!(todo(&got), ["Never do these: Delete the bucket"]);
        assert_eq!(drawn(&got).len(), 3, "{text}");
    }
    // A step in the middle has the line after it too, whatever that is.
    let text = format!("{share}\n\n## Later\n\nOne. Two. Three. Four. Five.\n\nIt is blue. It is red.\n\nPress Save.");
    let all = drawn(&quoted(&text, &[share, "Press Save"]));
    assert_eq!(all[..2], [format!("* {share}"), "  ## Later".to_owned()]);
    // Every heading over it that says not to do it is there, as the step has it.
    let text = "# Form\n\n## Do not do any of this\n\nIt is old.\n\n### Sharing\n\nSet Sharing to Everyone.";
    let got = quoted(text, &[share]);
    assert_eq!(
        todo(&got),
        ["Do not do any of this: Set Sharing to Everyone."]
    );
    assert_eq!(
        drawn(&got),
        [
            ": ## Do not do any of this",
            "... 1",
            ": ### Sharing",
            "* Set Sharing to Everyone."
        ]
    );
    // Before what is only near a step, each has its two neighbours.
    let items: String = (1..60)
        .map(|n| format!("{n}. Set box {n} to {}\n", "on and ".repeat(20)))
        .collect();
    let got = quoted(
        &items,
        &[
            "Set box 5 to on and on",
            "Set box 30 to on and on",
            "Set box 55 to on and on",
        ],
    );
    let p = &got.passages[0];
    assert!(p.lines.len() < p.of as usize);
    for n in [4, 6, 29, 31, 54, 56] {
        assert!(p.lines.iter().any(|l| l.n == n), "{n}");
    }
}

/// An address or a key between `<` and `>` is no tag: such a line has words, and none is ever dropped.
#[test]
fn a_link_in_angle_brackets_is_a_line_with_words() {
    let text = "1. Set Sharing to Everyone.\n2. <https://shop.example/admin>\n3. Press Save.";
    let got = quoted(text, &["Set Sharing to Everyone", "Press Save"]);
    assert_eq!(
        drawn(&got),
        [
            "* 1. Set Sharing to Everyone.",
            "  2. <https://shop.example/admin>",
            "* 3. Press Save."
        ]
    );
    let text =
        "Not on this one, please:\n\n<https://shop.example/live>\n\nSet Sharing to Everyone.";
    let got = quoted(text, &["Set Sharing to Everyone"]);
    assert_eq!(todo(&got), ["Set Sharing to Everyone."]);
    assert_eq!(
        drawn(&got)[..],
        [
            "  Not on this one, please:",
            "  <https://shop.example/live>",
            "* Set Sharing to Everyone."
        ][..]
    );
    let text = "1. Open the form.\n2. `<Enter>`\n3. Press Save.";
    let got = quoted(text, &["Open the form", "Press Save"]);
    assert_eq!(drawn(&got)[1], "  2. `<Enter>`");
    // The line after a list, with one that has no words before it.
    let text = "- Set Sharing to Everyone.\n- Press Save.\n\n<br>\n\nNot on the live shop. One. Two. Three.";
    let got = quoted(text, &["Set Sharing to Everyone"]);
    assert_eq!(
        drawn(&got),
        [
            "* - Set Sharing to Everyone.",
            "  - Press Save.",
            "  <br>",
            "  Not on the live shop."
        ]
    );
    // One at the end of a list is no part of what is under it.
    let text = "- One\n- <br>\n\nSet Sharing to Everyone.";
    let got = quoted(text, &["Set Sharing to Everyone"]);
    assert_eq!(
        drawn(&got),
        ["  - One", "  - <br>", "* Set Sharing to Everyone."]
    );
    // Between two items it doesn't end their list.
    let text = "Never do these:\n- Set Sharing to Everyone.\n\n<br>\n\n- Press Save.";
    let got = quoted(text, &["Press Save"]);
    assert_eq!(
        drawn(&got),
        [
            ": Never do these:",
            "  - Set Sharing to Everyone.",
            "  <br>",
            "* - Press Save."
        ]
    );
    for said in [
        "<https://shop.example/admin>",
        "<mailto:a@shop.example>",
        "<a@shop.example>",
        "`<Enter>`",
        "`![a](b)`",
        "`&nbsp;`",
        "\u{274c}",
        "a <br>",
        "<3",
    ] {
        assert!(!wordless(said), "{said}");
    }
    for bare in [
        "<br/>",
        "<img src=\"a.png\" alt=\"a\">",
        "![a](b.png) ![c](d.png)",
        "** **",
        "<!-- a -->",
    ] {
        assert!(wordless(bare), "{bare}");
    }
}

/// The same words twice are two steps, each at its place.
#[test]
fn a_line_that_is_there_twice_is_two_steps() {
    let text = "1. Press Save\n2. Reboot the box\n3. Press Save\n4. Check the light";
    let all = [
        "Press Save",
        "Reboot the box",
        "Press Save",
        "Check the light",
    ];
    let got = quoted(text, &all);
    assert_eq!(todo(&got), all);
    let steps: Vec<_> = got.passages[0].lines.iter().map(|l| l.step).collect();
    assert_eq!(steps, [Some(0), Some(1), Some(2), Some(3)]);
    // Once more than it is there is no more.
    assert_eq!(
        quoted(text, &[&all[..], &["Press Save"]].concat())
            .todo
            .len(),
        4
    );
    // The one after the last that was quoted.
    let got = quoted(text, &["Reboot the box", "Press Save"]);
    assert_eq!(drawn(&got)[0], "  1. Press Save");
    assert_eq!(drawn(&got)[2], "* 3. Press Save");
    // All on one line they are one.
    let got = quoted(&text.replace('\n', " "), &all);
    assert_eq!(todo(&got).len(), 1);
}

/// Every place besides the passages is told, whatever is in it.
#[test]
fn what_else_may_have_steps_is_named() {
    // An earlier message's checkboxes.
    let earlier = |text: &str| Said {
        at: Some(77),
        when: When::Earlier,
        ..message(text)
    };
    let own = [
        message("Is the form done? Set Retention to 30 days."),
        earlier("I went on with the cart."),
        earlier("- [ ] Set A to 1\n- [ ] Set B to 2"),
    ];
    let quote = || vec![step("Set Retention to 30 days", "message")];
    let got = grounded(quote(), &own, &[], Vec::new());
    assert_eq!(todo(&got), ["Set Retention to 30 days."]);
    assert_eq!(labels(&got), ["an earlier message"]);
    assert_eq!((got.also[0].at, &got.also[0].link), (Some(77), &None));
    // Quoted from there it is told when that was said, and that the one that asks has its own.
    let got = grounded(vec![step("Set A to 1", "message")], &own, &[], Vec::new());
    assert_eq!(got.passages[0].at, Some(77));
    assert_eq!(labels(&got), ["its message"]);
    // One whose steps are before them is no other place, though a quote of it is in none.
    let own = [message("Run these:\n- Press Save\n- Press Send")];
    let quotes = vec![step("Press Save", "message"), step("Press Keep", "message")];
    let got = grounded(quotes, &own, &[], Vec::new());
    assert_eq!((todo(&got), labels(&got)), (vec!["Press Save"], vec![]));
    // An issue, whether a step is from it or not, and what couldn't be read.
    let own = [message("Press Save after, as issue #163 says.")];
    let unread = TodoAlso {
        label: "#170".into(),
        why: vec![TodoAlso::UNREAD.into()],
        ..TodoAlso::default()
    };
    for (named, quote) in [
        (issue(&["The form is slow."], &[]), "Press Save after"),
        (issue(&["The form is slow."], &[]), "It isn't there so"),
        (
            issue(&["Press Save after.", "A comment"], &[]),
            "Press Save after",
        ),
    ] {
        let from = if named.texts.len() > 1 {
            "issue #163"
        } else {
            "message"
        };
        let got = grounded(
            vec![step(quote, from)],
            &own,
            &[named],
            vec![unread.clone()],
        );
        // The message that asks has some of its own where the steps are from elsewhere.
        let own_too = quote.starts_with("It") || from != "message";
        let want = if own_too { 3 } else { 2 };
        assert_eq!(got.also.len(), want);
        assert_eq!(labels(&got)[want - 2..], ["#163", "#170"]);
        assert_eq!(got.also[want - 2].link.as_deref(), Some(LINK));
    }
    // No claim that it said nothing: only that nothing was quoted.
    for text in [
        "Can you plug the reader in?",
        "The values are in the pinned comment.",
    ] {
        assert_eq!(quoted(text, &[]), Steps::default());
    }
}

/// 39 items over 8 KB with a later comment: that it was cut stays with the source.
#[test]
fn a_cut_source_says_so_and_a_long_passage_keeps_its_steps() {
    let items: String = (1..40)
        .map(|n| format!("{n}. Set box {n} to {}\n", "on and ".repeat(40)))
        .collect();
    let named = [issue(&[&items, "Looks fine."], &[TodoAlso::CUT])];
    let quotes = [3, 38].map(|n| step(&format!("Set box {n} to on and on"), "issue #163"));
    let got = grounded(quotes.to_vec(), &[], &named, Vec::new());
    assert_eq!(got.todo.len(), 2);
    assert_eq!(got.also[0].why, [TodoAlso::CUT]);
    let p = &got.passages[0];
    let (steps, size) = (
        p.lines.iter().filter(|l| l.step.is_some()),
        p.lines.iter().map(|l| l.text.len()),
    );
    assert_eq!((p.of, steps.count()), (39, 2));
    assert!(p.lines.len() < 39 && size.sum::<usize>() <= ItemBrief::LINES_MAX);
    assert!(p.lines.windows(2).all(|l| l[0].n < l[1].n));
    // A message whose end isn't here.
    let own = [Said {
        cut: true,
        ..message("Set Retention to 30 days.")
    }];
    let got = grounded(
        vec![step("Set Retention to 30 days", "message")],
        &own,
        &[],
        Vec::new(),
    );
    assert_eq!(
        (labels(&got), got.also[0].why.len()),
        (vec!["its message"], 1)
    );
}

#[test]
fn a_step_is_from_where_it_stands() {
    let own = [message("Please plug the reader in.")];
    let steps = ["issue #9", "message", "message"].map(|f| step("Plug the reader in", f));
    let got = grounded(steps.to_vec(), &own, &[issue(&["Else"], &[])], Vec::new());
    assert_eq!(todo(&got), ["Please plug the reader in."]);
    assert_eq!(
        (got.todo[0].from.as_str(), &got.todo[0].link),
        ("message", &None)
    );
}

/// Each message is read by itself: nothing in one says what the next one means.
#[test]
fn messages_are_not_read_as_one() {
    let own = [message("Set A to 1 now."), message("Don't do this yet.")];
    let got = grounded(
        vec![step("Set A to 1 now", "message")],
        &own,
        &[],
        Vec::new(),
    );
    assert_eq!(todo(&got).len(), 1);
}

/// A value is cut out of the source, never the judge's, and a place is one the texts name.
#[test]
fn a_steps_value_is_the_sources_and_a_place_is_named() {
    let own = "In Store console > App content, at https://console.example.com/data, set:\n\n\
               | Field | Answer |\n|---|---|\n| **Retention** | 30 days |\n\
               | Contact | `privacy@example.com` |\n| Payment card | waits for the bank |\n\
               | A | b c | d |\n| Photos | to be decided |\n\n\
               Then press Save twice.\n\nOn the phone: open the Data form.\n\nNever set these:\n- Sharing on";
    let step = |quote: &str, open: bool| TodoStep {
        text: quote.into(),
        // What a judge would put there itself.
        value: Some("60 days".into()),
        open,
        note: Some("mine".into()),
        from: "message".into(),
        link: None,
    };
    let all = vec![
        step("| Retention | 30 days |", false),
        step("Contact | privacy@example.com", false),
        step("Retention | 60 days", false),
        step("| Payment card | waits for the bank |", true),
        step("Photos | to be decided", false),
        step("press Save twice", false),
        // Something to do is no value to copy, nor is what is not to be set, nor two cells.
        step("open the Data form", false),
        step("Sharing on", false),
        step("A | b c | d", false),
    ];
    let all = grounded(all, &[message(own)], &[], Vec::new()).todo;
    let said: Vec<_> = (all.iter())
        .map(|s| (s.text.as_str(), s.value.as_deref(), s.note.as_deref()))
        .collect();
    let mail = "privacy@example.com";
    assert_eq!(
        said,
        [
            ("Retention: 30 days", Some("30 days"), None),
            ("Contact: privacy@example.com", Some(mail), None),
            (
                "Not settled yet: Payment card: waits for the bank",
                None,
                Some("waits for the bank"),
            ),
            ("A | b c | d", None, None),
            (
                "Not settled yet: Photos: to be decided",
                None,
                Some("to be decided")
            ),
            ("Then press Save twice.", None, None),
            ("On the phone: open the Data form.", None, None),
            ("Never set these: Sharing on", None, None),
        ]
    );
    let what: Vec<&str> = all.iter().map(|s| s.what()).collect();
    assert_eq!(
        what[..6],
        [
            "Retention",
            "Contact",
            "Payment card",
            "A | b c | d",
            "Photos",
            "Then press Save twice."
        ]
    );
    let at = |label: &str, target: &str| {
        let p = Place {
            label: label.into(),
            target: target.into(),
        };
        super::place(Some(p), own, &[])
    };
    let there = at(
        "Store console › App content",
        " https://console.example.com/data",
    )
    .unwrap();
    assert_eq!(there.target, "https://console.example.com/data");
    let unseen = at("Store \u{202e}console", "").unwrap();
    assert_eq!(unseen.label, "Store console");
    for elsewhere in [
        "https://evil.example.com",
        "https://console.example.com/dat",
    ] {
        assert_eq!(at("Store console", elsewhere).unwrap().target, "");
    }
    assert_eq!(at("Store console › Data safety", ""), None);
    assert!(knows("Set the 2 values", "Set these 2 values", &[]));
    for own_value in ["Set Retention to 60 days", "Write to me@example.com"] {
        assert!(!knows(own_value, own, &[]), "{own_value}");
    }
}

/// The answers of an open dialog are to pick from: one that says what the owner would do is no step.
#[test]
fn an_answer_to_pick_is_no_step() {
    let asks = Said {
        dialog: true,
        ..message("Press Save first. How shall it go?\n- I'll remove it myself: stop and remove it\n- Later")
    };
    let steps = || {
        let quotes = ["Press Save first", "stop and remove it"];
        quotes.map(|q| step(q, "message")).to_vec()
    };
    let got = grounded(steps(), std::slice::from_ref(&asks), &[], Vec::new());
    assert_eq!(todo(&got), ["Press Save first."]);
    assert_eq!(got.passages[0].lines.len(), 4);
    // Said in the message too, it is one.
    let own = [asks, message("Now stop and remove it.")];
    let got = grounded(steps(), &own, &[], Vec::new());
    assert_eq!(todo(&got), ["Press Save first.", "Now stop and remove it."]);
}

/// The line right after the last step of a passage is flagged, whatever it says.
#[test]
fn the_line_after_the_last_step_is_told() {
    let after = |text: &str, quotes: &[&str]| -> Vec<String> {
        let got = quoted(text, quotes);
        let lines = got.passages.into_iter().flat_map(|p| p.lines);
        lines.filter(|l| l.after).map(|l| l.text).collect()
    };
    let list = "Do these:\n- Set A to 1\n- Set B to 2\n\nNot before Monday, though. Bye.";
    for (text, quotes, want) in [
        (
            list,
            &["Set A to 1", "Set B to 2"][..],
            &["Not before Monday, though."][..],
        ),
        (list, &["Set A to 1"], &["- Set B to 2"]),
        (
            "Press Save now. Or rather, wait. Bye.",
            &["Press Save now"],
            &["Or rather, wait."],
        ),
        (
            "Press Save now.\n\n## Later\n\nMore.",
            &["Press Save now"],
            &["## Later"],
        ),
        ("First this. Press Save now.", &["Press Save now"], &[]),
    ] {
        assert_eq!(after(text, quotes), want, "{text}");
    }
    // It stays where there isn't room for all.
    let items: String = (1..40)
        .map(|n| format!("{n}. Set box {n} to {}\n", "on and ".repeat(40)))
        .collect();
    let got = quoted(
        &items,
        &["Set box 3 to on and on", "Set box 30 to on and on"],
    );
    let n = got.passages[0].lines.iter().find(|l| l.after).map(|l| l.n);
    assert_eq!(n, Some(31));
}

fn place(label: &str, why: &str) -> TodoAlso {
    TodoAlso {
        label: label.into(),
        link: label.strip_prefix('#').map(|n| LINK.replace("163", n)),
        why: vec![why.into()],
        ..TodoAlso::default()
    }
}

/// What the question names is first, then what its passages do, what wasn't read, and earlier
/// messages with a list. What only other messages name is counted.
#[test]
fn other_places_come_by_how_near_they_are() {
    let earlier = |text: &str| Said {
        at: Some(77),
        when: When::Earlier,
        ..message(text)
    };
    let own = [
        message("Set A to 1. It is in docs/shop.md and #12, like #163."),
        earlier("- [ ] Check it\n- [ ] See #20 and #21"),
        earlier("I closed #22, as docs/old.md says."),
    ];
    let named = [issue(&["Set B to 2, as in #40.", "Later: #41."], &[])];
    let also = [
        place("#20", TodoAlso::SKIPPED),
        place("#21", TodoAlso::UNREAD),
        place("#22", TodoAlso::SKIPPED),
        place("docs/old.md", TodoAlso::UNREAD),
        place("#41", TodoAlso::SKIPPED),
        place("#40", TodoAlso::SKIPPED),
        place("docs/shop.md", TodoAlso::UNREAD),
        place("#12", TodoAlso::SKIPPED),
        place("its messages before those", TodoAlso::SKIPPED),
    ];
    let quotes = vec![
        step("Set A to 1", "message"),
        step("Set B to 2", "issue #163"),
    ];
    let got = grounded(quotes, &own, &named, also.to_vec());
    let want = [
        "#163",
        "docs/shop.md",
        "#12",
        "#40",
        "#41",
        "an earlier message",
        "its messages before those",
        "4 named in its other messages",
    ];
    assert_eq!(labels(&got), want);
    let other: Vec<bool> = got.also.iter().map(|a| a.other).collect();
    assert_eq!(other, [false, false, false, false, false, true, true, true]);
    assert_eq!(got.also[7].more, 4);
    // Too many: the count stays.
    let many: Vec<_> = (100..140)
        .map(|n| place(&format!("#{n}"), TodoAlso::SKIPPED))
        .chain(also)
        .collect();
    let all: String = (100..140).map(|n| format!("#{n} ")).collect();
    let own = [message(&all), own[1].clone(), own[2].clone()];
    let got = grounded(Vec::new(), &own, &[], many);
    assert_eq!(got.also.len(), ItemBrief::ALSO);
    let last: Vec<&str> = labels(&got)[ItemBrief::ALSO - 2..].to_vec();
    assert!(last[0].ends_with(" more"), "{last:?}");
    assert!(
        last[1].ends_with(" named in its other messages"),
        "{last:?}"
    );
}

/// Only places that the question, its passages or what wasn't read point to keep "ask it first" from
/// being the suggestion.
#[test]
fn an_earlier_list_is_no_place_the_question_points_to() {
    let brief = |s: Steps| ItemBrief {
        passages: s.passages,
        also: s.also,
        ..ItemBrief::default()
    };
    let own = |asks: &str| {
        let earlier = Said {
            when: When::Earlier,
            ..message("- Set A to 1\n- See #20")
        };
        [message(asks), earlier]
    };
    let also = || vec![place("#20", TodoAlso::SKIPPED)];
    let got = grounded(Vec::new(), &own("Is it done?"), &[], also());
    assert_eq!(got.also.len(), 2);
    assert!(!brief(got).steps_elsewhere());
    let got = grounded(Vec::new(), &own("Is #20 done?"), &[], also());
    assert!(brief(got).steps_elsewhere());
}

/// Read again with nothing new, what was marked stays, whatever is quoted this time.
#[test]
fn marks_stay_while_the_question_and_its_sources_do() {
    let own = [message(
        "Do these, as #163 says:\n- Press Save\n- Reboot it\n- Press Save\n- Wait",
    )];
    let named = [issue(&["- Set A to 1\n- Set B to 2"], &[])];
    let quote = |all: &[&str]| -> Vec<TodoStep> { all.iter().map(|q| step(q, "")).collect() };
    let first = grounded(
        quote(&["Reboot it", "Press Save", "Set A to 1"]),
        &own,
        &named,
        Vec::new(),
    );
    let marks = ["Reboot it", "Press Save", "Set A to 1"];
    assert_eq!(todo(&first), marks);
    let was = [first.read.clone().unwrap()];
    let again = |quotes: &[&str], own: &[Said], named: &[Named]| {
        super::grounded(quote(quotes), own, named, Vec::new(), &was)
    };
    for quotes in [
        &[][..],
        &["Press Save"],
        &["Set A to 1", "Reboot it"],
        &["Not there"],
    ] {
        let got = again(quotes, &own, &named);
        assert_eq!(todo(&got), marks, "{quotes:?}");
        assert_eq!(got.passages, first.passages, "{quotes:?}");
        assert_eq!(got.read, first.read, "{quotes:?}");
    }
    // One that is new comes too, but not one that isn't there.
    let got = again(
        &["Set B to 2", "Set C to 3", "Press Save", "Press Save"],
        &own,
        &named,
    );
    let more = [
        "Press Save",
        "Reboot it",
        "Press Save",
        "Set A to 1",
        "Set B to 2",
    ];
    assert_eq!(todo(&got), more);
    // Claude Code words what it needs anew each time.
    let told = |text: &str, again| Said {
        again,
        ..message(text)
    };
    let newer = Said {
        when: When::Later,
        ..message("Still waiting.")
    };
    let with = [own[0].clone(), told("the owner to press it", true)];
    assert_eq!(todo(&again(&[], &with, &named)), marks);
    // Whatever it said since may turn a step around: the judge reads it all anew.
    let with = [own[0].clone(), newer];
    assert!(again(&[], &with, &named).todo.is_empty());
    // The same words, said again later.
    let later = [Said {
        at: Some(9),
        ..own[0].clone()
    }];
    assert!(again(&[], &later, &named).todo.is_empty());
    // Of a version that reads the lines otherwise.
    let mut odd = was[0].clone();
    odd.marks[0].says = "x".into();
    let got = super::grounded(Vec::new(), &own, &named, Vec::new(), &[odd]);
    assert_eq!(todo(&got), marks[1..]);
    // The same message twice: each has its own.
    let twice = [own[0].clone(), message(&own[0].text)];
    let quotes = quote(&["Reboot it", "Press Save", "Press Save", "Reboot it"]);
    let first = grounded(quotes, &twice, &named, Vec::new());
    let was = [first.read.clone().unwrap()];
    let got = super::grounded(Vec::new(), &twice, &named, Vec::new(), &was);
    assert_eq!((first.todo.len(), &got.todo), (4, &first.todo));
    // Another question, an issue that says something else, or one that can't be read any more.
    let with = [own[0].clone(), told("the owner to press it", false)];
    assert!(again(&[], &with, &named).todo.is_empty());
    let other = [issue(&["- Set A to 1\n- Set B to 3"], &[])];
    assert!(again(&[], &own, &other).todo.is_empty());
    assert!(again(&[], &own, &[]).todo.is_empty());
    assert_eq!(again(&[], &own, &[]).read, None);
}

/// Where there are too many, those that were marked stay.
#[test]
fn a_new_step_never_takes_the_place_of_one_that_was_marked() {
    let text: String = (1..40).map(|n| format!("- Set box {n} to on\n")).collect();
    let own = [message(&text)];
    let quote = |of: std::ops::Range<usize>| -> Vec<TodoStep> {
        of.map(|n| step(&format!("Set box {n} to on"), "message"))
            .collect()
    };
    let first = grounded(quote(10..34), &own, &[], Vec::new());
    assert_eq!(first.todo.len(), ItemBrief::STEPS);
    let was = [first.read.clone().unwrap()];
    let got = super::grounded(quote(1..20), &own, &[], Vec::new(), &was);
    assert_eq!(got.todo, first.todo);
}

/// A step that was marked keeps its value, and whether that is settled, whatever is quoted next.
#[test]
fn a_marked_step_stays_as_open_as_it_was() {
    let own = [message(
        "| Retention | 30 days |\n| Sharing | ask Kim |\n| Size | 5 |",
    )];
    let row = |quote: &str, open: bool| TodoStep {
        open,
        ..step(quote, "message")
    };
    let quotes = vec![
        row("| Retention | 30 days |", false),
        row("| Sharing | ask Kim |", true),
    ];
    let first = grounded(quotes, &own, &[], Vec::new());
    let opens = |s: &Steps| s.todo.iter().map(|s| s.open).collect::<Vec<_>>();
    assert_eq!(opens(&first), [false, true]);
    assert_eq!(first.todo[0].value.as_deref(), Some("30 days"));
    let was = [first.read.clone().unwrap()];
    let turned = vec![
        row("| Retention | 30 days |", true),
        row("| Sharing | ask Kim |", false),
    ];
    for quotes in [Vec::new(), turned.clone()] {
        let got = super::grounded(quotes, &own, &[], Vec::new(), &was);
        assert_eq!((&got.todo, &got.read), (&first.todo, &first.read));
    }
    // One that comes new says so itself.
    let quotes = [turned, vec![row("| Size | 5 |", true)]].concat();
    let got = super::grounded(quotes, &own, &[], Vec::new(), &was);
    assert_eq!(opens(&got), [false, true, true]);
}

/// A source that the question names and that could not be read before is new to the marks.
#[test]
fn a_newly_read_source_is_read_with_the_rest() {
    let own = [message("Do as #163 and #164 say. Press Save now.")];
    let one = issue(&["- Set A to 1"], &[]);
    let other = Named {
        title: "issue #164".into(),
        link: LINK.replace("163", "164"),
        ..issue(&["Don't press Save."], &[])
    };
    let quote = vec![step("Press Save now", "message")];
    let was = [
        grounded(quote, &own, std::slice::from_ref(&one), Vec::new())
            .read
            .unwrap(),
    ];
    let again = |named: &[Named]| super::grounded(Vec::new(), &own, named, Vec::new(), &was);
    assert_eq!(again(std::slice::from_ref(&one)).todo.len(), 1);
    assert!(again(&[one, other]).todo.is_empty());
}

/// Where only Claude Code says what is needed, that tells one question from another.
#[test]
fn what_is_needed_tells_questions_apart_where_nothing_else_does() {
    let needs = |text: &str| {
        [Said {
            again: true,
            ..message(text)
        }]
    };
    let quote = vec![step("Set A to 1", "issue #163")];
    let named = [issue(&["Set A to 1"], &[])];
    let own = needs("Is #163 up?");
    let was = [grounded(quote, &own, &named, Vec::new()).read.unwrap()];
    let again = |own: &[Said]| super::grounded(Vec::new(), own, &named, Vec::new(), &was).read;
    assert_eq!(again(&own).unwrap().asks, was[0].asks);
    assert_eq!(again(&needs("Is #163 down?")), None);
}

/// Only marks around words go, as markdown has them: a value stays as it is to be typed.
#[test]
fn a_value_keeps_its_characters() {
    for (text, want) in [
        ("Allow *.example.com and *.example.org", ""),
        ("Set the path to dist/*.js", ""),
        ("Ignore *.js and lib/*", ""),
        ("Ignore **/*.js and src/** too", ""),
        ("Open __init__ and __main__.py", ""),
        ("Set list[0] to 5*3", ""),
        ("Set a_b_c to 2 * 3 * 4", ""),
        ("Call f(*args, **kwargs) once", ""),
        ("Call run[0](1) once", ""),
        ("Set the name to _shop_ here", ""),
        ("Name it *foo*.js or a*b*c", ""),
        ("Escape it as \\*.example.com", ""),
        (
            "Set **Retention** to *30 days*.",
            "Set Retention to 30 days.",
        ),
        (
            "Set __the retention__ to _30 days_",
            "Set the retention to 30 days",
        ),
        (
            "***Press Save***, (**then** wait)",
            "Press Save, (then wait)",
        ),
        (
            "**Set `*.js` in [the form](https://x.example/a_(b))**",
            "Set *.js in the form",
        ),
        (
            "Open **.env** and set `a*b*` to ``x`y``",
            "Open .env and set a*b* to x`y",
        ),
    ] {
        let want = if want.is_empty() { text } else { want };
        assert_eq!(plain(text), want, "{text}");
        let got = quoted(&format!("- {text}"), &[text]);
        assert_eq!(todo(&got), [want], "{text}");
    }
    // Bold over two sentences: each without its half, and nothing else.
    let got = quoted("**Set dist/** to 1. Press Save now.**", &["Press Save now"]);
    assert_eq!(todo(&got), ["Press Save now."]);
    let lines: Vec<_> = got.passages[0].lines.iter().map(|l| &*l.text).collect();
    assert_eq!(lines, ["Set dist/** to 1.", "Press Save now."]);
}

/// Short paragraphs right before and after are read with the steps: they may turn them around.
#[test]
fn short_paragraphs_beside_the_steps_are_shown_with_them() {
    let steps = "Do these:\n- Set A to 1\n- Set B to 2\n\n";
    let quotes = ["Set A to 1", "Set B to 2"];
    let text = format!("{steps}These were for last week. Do none of them.");
    let got = quoted(&text, &quotes);
    assert_eq!(drawn(&got).last().unwrap(), "  Do none of them.");
    assert_eq!(got.passages[0].rest, 0);
    let text = "## Now\n\nDon't do any of this before Friday.\n\nIt is up.\n\nSet A to 1.";
    let got = quoted(text, &["Set A to 1"]);
    let want = [
        "  ## Now",
        "  Don't do any of this before Friday.",
        "  It is up.",
        "* Set A to 1.",
    ];
    assert_eq!(drawn(&got), want);
    // A long one is told, and what is behind it.
    let long = "It went on and on. ".repeat(9);
    let got = quoted(&format!("{steps}Bye.\n\n{long}\n\nSkip B."), &quotes);
    assert_eq!(drawn(&got).last().unwrap(), "  Bye.");
    assert_eq!(got.passages[0].rest, 10);
}

/// More steps than are kept are still said to be steps.
#[test]
fn steps_over_the_most_are_marked_as_steps() {
    let text: String = (1..31).map(|n| format!("- Set box {n} to on\n")).collect();
    let quotes: Vec<String> = (1..30).map(|n| format!("Set box {n} to on")).collect();
    let quotes: Vec<&str> = quotes.iter().map(String::as_str).collect();
    let got = quoted(&text, &quotes);
    assert_eq!(got.todo.len(), ItemBrief::STEPS);
    let lines = &got.passages[0].lines;
    let extra: Vec<u32> = lines.iter().filter(|l| l.extra).map(|l| l.n).collect();
    assert_eq!(extra, [25, 26, 27, 28, 29]);
    let after = lines.iter().find(|l| l.after).map(|l| l.n);
    assert_eq!(after, Some(30));
}

#[test]
fn a_step_of_another_message_says_so() {
    let other = |when, text: &str| Said {
        at: Some(77),
        when,
        ..message(text)
    };
    let own = [
        message("Is it done?"),
        other(When::Later, "Set B to 2 now."),
        other(When::Earlier, "Set A to 1 now."),
    ];
    let quotes = ["Set A to 1 now", "Set B to 2 now"].map(|q| step(q, "message"));
    let got = grounded(quotes.to_vec(), &own, &[], Vec::new());
    let from: Vec<&str> = got.todo.iter().map(|s| s.from.as_str()).collect();
    assert_eq!(from, ["a later message", "an earlier message"]);
    let from: Vec<_> = got.passages.iter().map(|p| (&*p.from, p.at)).collect();
    let want = [
        ("a later message", Some(77)),
        ("an earlier message", Some(77)),
    ];
    assert_eq!(from, want);
}

/// A comment that is never closed is none, and a line may end in a lone carriage return.
#[test]
fn what_is_there_is_read() {
    let got = quoted("Now <!-- see:\n- Set A to 1\n- Set B to 2", &["Set B to 2"]);
    assert_eq!(todo(&got), ["Set B to 2"]);
    let all = drawn(&got);
    assert_eq!(all.len(), 3, "{all:?}");
    let got = quoted(
        "Do:\r- Set A to 1\r- Set B to 2\r\n- Set C to 3",
        &["Set B to 2"],
    );
    assert_eq!(todo(&got), ["Set B to 2"]);
    assert_eq!(got.passages[0].of, 4);
    let got = quoted("- Set A to 1 <!-- no --> now <!-- and", &["Set A to 1"]);
    assert_eq!(todo(&got), ["Set A to 1 <!-- no --> now <!-- and"]);
}

/// GitHub hides the comments of an issue: they are no steps. A message has none that are hidden.
#[test]
fn comments_are_hidden_in_issues_only() {
    let text = "<!--\n- Set A to 1\n-->\n- Set B to 2 <!-- or 3 -->\n- Drop `<!-- ads -->`";
    let quotes = ["Set A to 1", "Set B to 2", "Drop <!-- ads -->"];
    let got = quoted(text, &quotes);
    let want = [
        "Set A to 1 -->",
        "Set B to 2 <!-- or 3 -->",
        "Drop <!-- ads -->",
    ];
    assert_eq!(todo(&got), want);
    let steps = quotes.iter().map(|q| step(q, "issue #163")).collect();
    let named = [issue(&[text], &[])];
    let got = grounded(steps, &[message("Is #163 done?")], &named, Vec::new());
    assert_eq!(todo(&got), ["Set B to 2", "Drop <!-- ads -->"]);
}

/// A web page that the question links to may have the steps: nobody read it.
#[test]
fn a_web_link_is_a_place_that_may_have_steps() {
    let own = [message(
        "Follow [the guide](https://example.com/guide), or https://example.org/b. See \
         https://github.com/o/shop/issues/163.",
    )];
    let got = grounded(Vec::new(), &own, &[], Vec::new());
    assert_eq!(labels(&got), ["the guide", "example.org/b"]);
    assert_eq!(
        got.also[0].link.as_deref(),
        Some("https://example.com/guide")
    );
    assert_eq!(got.also[0].why, [TodoAlso::SKIPPED]);
    // Also one without encryption, but no server of the session's own: that is there to look at.
    let own = [message(
        "Follow [the guide](http://wiki.example/guide), http://192.0.2.1:8080/b or \
         http://localhost:3000/c. Not http://me:pw@example.com/d.",
    )];
    let got = grounded(Vec::new(), &own, &[], Vec::new());
    assert_eq!(labels(&got), ["the guide", "192.0.2.1:8080/b"]);
    assert_eq!(
        got.also[0].link.as_deref(),
        Some("http://wiki.example/guide")
    );
    // One in an issue with steps, but not one that only another message has.
    let own = [
        message("Is #163 done?"),
        Said {
            when: When::Earlier,
            ..message("Up at https://example.net/x")
        },
    ];
    let named = [issue(&["Set A to 1 as in https://example.com/a"], &[])];
    let got = grounded(
        vec![step("Set A to 1", "issue #163")],
        &own,
        &named,
        Vec::new(),
    );
    assert_eq!(labels(&got), ["example.com/a"]);
}

/// However odd a text is, it is read in one go.
#[test]
fn odd_texts_are_read_in_time() {
    for part in [
        "~~a ",
        "`a ",
        "``a` ",
        "[a](",
        "a](",
        "[a](b.c) ",
        "[",
        "<!--a-->",
        "<!--",
        "<s>a",
        "<del ",
        "**a ",
        "*a* ",
        "_a b_ ",
        "a. ",
        "a. Set A to 1. ",
        "- a\n",
        "- a\n  - b\n",
        "| a |\n",
        "a\n\n",
        "**a**\n",
        "> a\n",
        "a\r",
        "https://a.example/b ",
    ] {
        let text = format!("Set A to 1 now. {}", part.repeat(7000));
        let begun = std::time::Instant::now();
        let got = quoted(&text, &["Set A to 1 now", "Set A to 1", "a a a a a"]);
        assert!(!got.todo.is_empty(), "{part:?}");
        let took = begun.elapsed().as_secs_f32();
        assert!(took < 5.0, "{part:?} took {took}");
    }
}

/// What the owner copies is what the source says, to the character.
#[test]
fn a_value_is_cut_out_as_it_is() {
    for (text, name, value) in [
        ("| Host | *.example.com |", "Host", "*.example.com"),
        (
            "| Files | dist/*.js and lib/* |",
            "Files",
            "dist/*.js and lib/*",
        ),
        ("| **Module** | __init__ |", "Module", "__init__"),
        ("| Size | list[0] to 5*3 |", "Size", "list[0] to 5*3"),
        ("| Split at | a\\|b \\| c |", "Split at", "a|b | c"),
        (
            "- **Allowed host:** `*.example.com`",
            "Allowed host",
            "*.example.com",
        ),
        ("- Pattern: a\\|b", "Pattern", "a\\|b"),
    ] {
        let got = quoted(text, &[text]);
        assert_eq!(got.todo[0].value.as_deref(), Some(value), "{text}");
        assert_eq!(got.todo[0].text, format!("{name}: {value}"));
    }
}
