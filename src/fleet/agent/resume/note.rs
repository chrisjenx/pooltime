//! What a session is told when its machine is back.

use super::due::Missed;
use super::was::What;

/// The most schedules and lost commands that are named.
const MAX_NAMED: usize = 8;

/// What a message is about.
pub struct About<'a> {
    pub machine: &'a str,
    /// Unix ms.
    pub down: u64,
    pub up: u64,
    /// The machine itself went down, not just the session's process.
    pub rebooted: bool,
    /// It had this message before, and its process ended again since.
    pub again: bool,
    /// Somebody has written to it since.
    pub spoken: bool,
    /// Claude Code ended its process, and commands of its own ran on.
    pub ran_on: bool,
    /// Its worktree is gone, and it goes on in this folder.
    pub elsewhere: Option<&'a str>,
    pub what: What,
    /// What the session needed from its user, in Claude Code's words.
    pub needs: Option<&'a str>,
    /// Commands it had running in the background.
    pub lost: &'a [String],
    pub missed: &'a [Missed],
}

/// `30 Dec 00:06:22`, local time.
pub fn when(ms: u64) -> String {
    let Ok(utc) = time::OffsetDateTime::from_unix_timestamp((ms / 1000) as i64) else {
        return "?".into();
    };
    let t = utc.to_offset(crate::analytics::local_offset(utc));
    let month = t.month().to_string();
    format!(
        "{} {} {:02}:{:02}:{:02}",
        t.day(),
        &month[..3],
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// `text` on one line, cut at `most` characters.
fn line(text: &str, most: usize) -> String {
    let one: Vec<&str> = text.split_whitespace().collect();
    let one = one.join(" ").replace('`', "'");
    match one.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &one[..at]),
        None => one,
    }
}

/// How every message of this restart begins: by it one that arrived is known again.
pub fn first_line(machine: &str, down: u64, up: u64, rebooted: bool) -> String {
    let (machine, down, up) = (line(machine, 100), when(down), when(up));
    match rebooted {
        true => format!("[pooltime] {machine} went down at {down} and was back at {up}."),
        false => format!("[pooltime] Your process on {machine} ended after {down}, seen at {up}."),
    }
}

/// Whether `line` is the first of a message of [`text`].
pub fn starts(line: &str) -> bool {
    let of =
        |a: &str, b: &str| line.starts_with("[pooltime] ") && line.contains(a) && line.contains(b);
    of(" went down at ", " and was back at ") || of("] Your process on ", " ended after ")
}

/// Whether `line` is a later one of it.
pub fn has(line: &str) -> bool {
    [
        "When your process ended you were ",
        "You were in the middle of a turn.",
        "Your turn was over, but something you had started",
        "A question to your user was open",
        "Your plan was waiting for your user's approval.",
        "A permission prompt was open",
        "You had asked your user something and were waiting",
        "Every process you had then is gone:",
        "What ended with your process is gone:",
        "Your folder is gone, so you are in `",
        "This was due while ",
        "- schedule `",
        "- the wake-up you had set yourself",
        "Ask your user first, as said above",
    ]
    .iter()
    .any(|l| line.starts_with(l))
        || line.starts_with("- and ") && line.ends_with(" more: see CronList")
}

/// Holds for every kind: what had just been let through may have run, too.
const CHECK: &str = " Look first at how things stand now. A command that was cut off may have taken \
     effect, wholly or in part: check before you repeat one, above all a push, a merge, a release, a \
     deploy, a migration or a message you sent.";

pub fn text(a: &About) -> String {
    let mut s = first_line(a.machine, a.down, a.up, a.rebooted);
    s.push_str(match a.rebooted {
        true => " Your process was cut off with it, and pooltime has started you again.",
        false => " The machine stayed up. pooltime has started you again.",
    });
    s.push_str(" This is an automatic message, not from your user.");
    if a.again {
        s.push_str(" You were told so once already, and then your process ended again.");
    }
    let asks = a.what.asks();
    let needs = a.needs.map(|n| line(n, 300)).filter(|n| !n.is_empty());
    let needs = needs.map(|n| format!(" (`{n}`)")).unwrap_or_default();
    match a.what {
        // Whatever it was at: they may have answered it, or want something else.
        _ if a.spoken => s.push_str(&format!(
            "\n\nWhen your process ended you were {}{needs}. You have been written to since: that is \
             newer than this message, so go by it. Only what it leaves open is still to be done or \
             asked.",
            a.what.words()
        )),
        What::Turn => s.push_str("\n\nYou were in the middle of a turn."),
        What::Work => s.push_str(
            "\n\nYour turn was over, but something you had started in the background was still \
             running.",
        ),
        What::Question => s.push_str(&format!(
            "\n\nA question to your user was open{needs}. That dialog is gone and they have not \
             answered it: take nothing for their answer, this message neither. Ask the same again \
             now with AskUserQuestion, and do nothing before it that waits for the answer."
        )),
        What::Plan => s.push_str(
            "\n\nYour plan was waiting for your user's approval. They have not approved it, and \
             this message doesn't either: present it again now.",
        ),
        What::Prompt => s.push_str(&format!(
            "\n\nA permission prompt was open{needs}. As far as pooltime can tell nobody \
             answered it and that call did not run. If it didn't and you still need it, make the call \
             again: your user is asked again. Don't look for a \
             way around the prompt."
        )),
        What::Asked => s.push_str(&format!(
            "\n\nYou had asked your user something and were waiting for them{needs}. They have not \
             answered: take nothing for their answer, this message neither. Ask again in a sentence \
             or two, and stop there."
        )),
        What::Schedule | What::Idle | What::Finished => {}
    }
    s.push_str(match a.ran_on {
        true => {
            "\n\nWhat ended with your process is gone: watchers and subagents. Commands you had started in \
             the background ran on: see which still run, and what they came to, before you start one again."
        }
        false => {
            "\n\nEvery process you had then is gone: commands in the background, watchers, dev servers, \
             emulators, subagents."
        }
    });
    if !a.lost.is_empty() {
        let named: Vec<String> = a
            .lost
            .iter()
            .take(MAX_NAMED)
            .map(|l| format!("`{}`", line(l, 160)))
            .collect();
        s.push_str(&format!(
            " As far as pooltime can tell: {}.",
            named.join(", ")
        ));
    }
    s.push_str(CHECK);
    if let Some(at) = a.elsewhere {
        s.push_str(&format!(
            "\n\nYour folder is gone, so you are in `{}` now. Others may be at work there: make a \
             worktree of your own before you change anything.",
            line(at, 500)
        ));
    }
    if !a.spoken && !asks && !matches!(a.what, What::Schedule) {
        s.push_str(
            " Then go on with what you were doing, and start again only what you still need. If \
             nothing is left to do, say so and stop.",
        );
    }
    if !a.missed.is_empty() {
        s.push_str(&format!(
            "\n\nThis was due while {} and did not run. Do each once now, however often it was \
             missed; don't schedule it again for that:",
            match a.rebooted {
                true => "the machine was down",
                false => "your process was gone",
            }
        ));
        for m in a.missed.iter().take(MAX_NAMED) {
            let kind = match &m.cron {
                Some(c) => format!("schedule `{}`", line(c, 100)),
                None => "the wake-up you had set yourself".into(),
            };
            s.push_str(&format!(
                "\n- {kind}, due {}: {}",
                when(m.at),
                line(&m.prompt, 2000)
            ));
        }
        if a.missed.len() > MAX_NAMED {
            s.push_str(&format!(
                "\n- and {} more: see CronList",
                a.missed.len() - MAX_NAMED
            ));
        }
        if asks {
            s.push_str("\nAsk your user first, as said above, unless this doesn't depend on it.");
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn about(what: What) -> About<'static> {
        About {
            machine: "mini-1",
            down: 1_798_614_382_000,
            up: 1_798_614_786_000,
            rebooted: true,
            again: false,
            spoken: false,
            ran_on: false,
            elsewhere: None,
            what,
            needs: Some("answer: Which `one`?\n(A / B)"),
            lost: &[],
            missed: &[],
        }
    }

    /// None of it is taken for the owner's words ([`crate::fleet::ask::without_pooltimes`]).
    #[test]
    fn all_of_it_is_known_as_pooltimes() {
        use What::*;
        let missed: Vec<_> = (0..MAX_NAMED + 2)
            .map(|i| Missed {
                cron: (i % 2 == 0).then(|| "0 9 * * *".to_owned()),
                at: 1_798_614_382_000,
                prompt: "Merge it\nnow".into(),
            })
            .collect();
        for what in [
            Turn, Work, Question, Plan, Prompt, Asked, Schedule, Idle, Finished,
        ] {
            for (spoken, rebooted) in [(false, true), (true, false)] {
                let a = About {
                    spoken,
                    rebooted,
                    ran_on: !rebooted,
                    missed: &missed,
                    ..about(what)
                };
                let left = crate::fleet::ask::without_pooltimes(&text(&a));
                assert_eq!(left, "");
            }
        }
    }

    #[test]
    fn each_kind_is_told_what_it_was_at() {
        for (what, has, not) in [
            (What::Turn, "middle of a turn", "AskUserQuestion"),
            (What::Work, "in the background was still", "AskUserQuestion"),
            (
                What::Question,
                "(`answer: Which 'one'? (A / B)`)",
                "go on with what",
            ),
            (What::Plan, "present it again", "go on with what"),
            (What::Prompt, "did not run", "go on with what"),
            (What::Asked, "Ask again in a sentence", "go on with what"),
        ] {
            let t = text(&about(what));
            assert!(t.starts_with("[pooltime] mini-1 went down at "), "{t}");
            assert!(t.contains(has), "{what:?}: {t}");
            assert!(!t.contains(not), "{what:?}: {t}");
            assert!(
                t.contains("not from your user") && t.contains("check before"),
                "{t}"
            );
            assert!(!t.contains("was due while"), "{t}");
        }
    }

    #[test]
    fn it_says_that_the_machine_went_down_only_when_it_did() {
        let t = text(&About {
            rebooted: false,
            ..about(What::Turn)
        });
        assert!(!t.contains("went down") && t.contains("stayed up"), "{t}");
    }

    /// It would go on with its git commands in the main checkout.
    #[test]
    fn one_that_goes_on_in_another_folder_is_told() {
        let t = text(&About {
            elsewhere: Some("/r/app"),
            ..about(What::Turn)
        });
        let said = t.lines().find(|l| l.contains("you are in `/r/app` now"));
        assert!(said.is_some_and(has), "{t}");
        assert!(!text(&about(What::Turn)).contains("Your folder"));
    }

    #[test]
    fn what_was_written_since_counts_more() {
        for what in [
            What::Question,
            What::Plan,
            What::Prompt,
            What::Asked,
            What::Turn,
        ] {
            let t = text(&About {
                spoken: true,
                ..about(what)
            });
            assert!(t.contains("go by it"), "{t}");
            for no in ["not answered", "Ask the same", "Then go on", "not approved"] {
                assert!(!t.contains(no), "{t}");
            }
        }
    }

    #[test]
    fn missed_schedules_and_lost_commands_are_named() {
        let missed = [
            Missed {
                at: 1_798_614_400_000,
                cron: Some("0 9 * * *".into()),
                prompt: "stand\nup".into(),
            },
            Missed {
                at: 1_798_614_500_000,
                cron: None,
                prompt: "look at CI".into(),
            },
        ];
        let lost = ["npm run dev".to_owned()];
        let t = text(&About {
            missed: &missed,
            lost: &lost,
            ..about(What::Schedule)
        });
        assert!(t.contains("- schedule `0 9 * * *`, due "), "{t}");
        assert!(t.contains(": stand up\n"), "{t}");
        assert!(
            t.contains("- the wake-up you had set yourself, due "),
            "{t}"
        );
        assert!(t.contains("`npm run dev`"), "{t}");
    }
}
