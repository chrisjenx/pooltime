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
pub fn first_line(machine: &str, down: u64, up: u64) -> String {
    format!(
        "[pooltime] {} went down at {} and was back at {}.",
        line(machine, 100),
        when(down),
        when(up)
    )
}

pub fn text(a: &About) -> String {
    let mut s = first_line(a.machine, a.down, a.up);
    s.push_str(
        " Your process was cut off with it, and pooltime has started you again. This is an \
         automatic message, not from your user.",
    );
    let asks = matches!(
        a.what,
        What::Question | What::Plan | What::Prompt | What::Asked
    );
    let needs = a.needs.map(|n| line(n, 300)).filter(|n| !n.is_empty());
    let needs = needs.map(|n| format!(" (`{n}`)")).unwrap_or_default();
    match a.what {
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
            "\n\nA permission prompt was open{needs}. Nobody answered it, so that call did not run. \
             If you still need it, make the call again: your user is asked again. Don't look for a \
             way around the prompt."
        )),
        What::Asked => s.push_str(&format!(
            "\n\nYou had asked your user something and were waiting for them{needs}. They have not \
             answered: take nothing for their answer, this message neither. Ask again in a sentence \
             or two, and stop there."
        )),
        What::Schedule | What::Idle | What::Finished => {}
    }
    s.push_str(
        "\n\nEvery process you had is gone: commands in the background, watchers, dev servers, \
         emulators, subagents.",
    );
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
    if !asks && !matches!(a.what, What::Schedule) {
        s.push_str(
            " Look first at how things stand now. A command that was cut off may have taken effect, \
             wholly or in part: check before you repeat one, above all a push, a merge, a release, a \
             deploy, a migration or a message you sent. Then go on with what you were doing, and \
             start again only what you still need. If nothing is left to do, say so and stop.",
        );
    }
    if !a.missed.is_empty() {
        s.push_str(
            "\n\nThis was due while the machine was down and did not run. Do each once now, however \
             often it was missed; don't schedule it again for that:",
        );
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
            what,
            needs: Some("answer: Which `one`?\n(A / B)"),
            lost: &[],
            missed: &[],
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
            assert!(t.contains("not from your user"), "{t}");
            assert!(!t.contains("was due while"), "{t}");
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
