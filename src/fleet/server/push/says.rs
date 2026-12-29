//! What a push says a session needs, or came to, in the session's own words: only with
//! `include_names` ([`super::Notice::of`]). One line with credentials masked, short enough to read
//! on a lock screen. Of a command only the program is named, as its arguments may hold anything.

use crate::fleet::asking::{asking, sentences};
use crate::fleet::claude::peek::redact;
use crate::fleet::proto::{hides, FleetSession};
use crate::fleet::{dialog, guess};

use super::watch;

/// The most characters of a question or a result.
const MAX: usize = 200;

/// What the session waits for: its own question or prompt, else the first on its board. `None` where
/// nobody knows, or another session has it.
pub fn ask(s: &FleetSession) -> Option<String> {
    if !watch::needs_input(s) {
        let board = s.info.board.as_ref().filter(|b| b.live && b.waiting > 0)?;
        return question(board.asks.as_deref()?, board.waiting - 1);
    }
    let needs = s.info.needs.as_deref().unwrap_or_default().trim();
    if let Some(line) = needs.strip_prefix(dialog::LINE) {
        return match &s.info.asked {
            Some(a) => question(&a.text, a.more),
            None => question(without_options(line), 0),
        };
    }
    match needs.strip_prefix("approve ").and_then(wants) {
        Some(wants) => Some(wants),
        None => question(needs, 0),
    }
}

/// What the finished session came to.
pub fn result(s: &FleetSession) -> Option<String> {
    let said = s.info.result.as_ref().or(s.info.detail.as_ref())?;
    start(&line(said)?)
}

/// `text` on one line, as anybody may see it over the owner's shoulder.
pub fn line(text: &str) -> Option<String> {
    let mut text = redact(text);
    // A key block that was cut off before its end isn't one to `redact`.
    let key = text.match_indices("-----BEGIN ").find(|(at, begin)| {
        let rest = &text[at + begin.len()..];
        let kind = rest.split("-----").next().unwrap_or_default();
        kind.contains("PRIVATE KEY") && !rest.contains("-----END ")
    });
    if let Some((at, _)) = key {
        text.truncate(at);
        text.push_str(crate::fleet::claude::peek::HIDDEN);
    }
    let shown: String = (text.chars().filter(|c| !hides(*c)))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    let one = guess::no_home_paths(&one);
    (!one.is_empty()).then_some(one)
}

/// `text`, shortened to the sentence that asks and what fits before it, and how many `more` there are.
fn question(text: &str, more: u32) -> Option<String> {
    let all = line(text)?;
    let mut said = if all.chars().count() <= MAX {
        all
    } else {
        let a = asking(&all);
        let mut said = a.ask;
        for r in sentences(&a.before).into_iter().rev() {
            let longer = format!("{} {said}", a.before[r].trim());
            if longer.chars().count() > MAX {
                break;
            }
            said = longer;
        }
        cut(&said)
    };
    if let Some(first) = said.chars().next().filter(char::is_ascii_lowercase) {
        said.replace_range(..1, &first.to_ascii_uppercase().to_string());
    }
    Some(match more {
        0 => said,
        n => format!("{said} +{n} more"),
    })
}

/// The sentences at the start of `text` that fit, else as much of the first as does.
fn start(text: &str) -> Option<String> {
    if text.chars().count() <= MAX {
        return Some(text.to_owned());
    }
    let ends = sentences(text).into_iter().map(|r| r.end);
    let fits = ends.take_while(|end| text[..*end].chars().count() <= MAX);
    Some(match fits.last() {
        Some(end) => text[..end].to_owned(),
        None => cut(text),
    })
}

/// `text` in at most [`MAX`] characters, cut between words where there are any.
fn cut(text: &str) -> String {
    if text.chars().count() <= MAX {
        return text.to_owned();
    }
    let head: String = text.chars().take(MAX - 1).collect();
    let at = head.rfind(' ').filter(|at| *at > head.len() / 2);
    let head = head[..at.unwrap_or(head.len())].trim_end_matches([' ', ',', ';', ':']);
    format!("{head}…")
}

/// Claude Code's line of a dialog without the options it ends in: `Which one? (A · B)`.
fn without_options(line: &str) -> &str {
    let line = line.trim();
    let mut depth = 0;
    for (at, c) in line.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            let asks = line[..at].trim_end();
            return if asks.is_empty() || !line.ends_with(')') {
                line
            } else {
                asks
            };
        }
    }
    line
}

/// What a permission prompt is for, from Claude Code's `<tool>: <what>`. `None` when it names no
/// tool ("approve the plan").
fn wants(what: &str) -> Option<String> {
    let (tool, of) = what.split_once(':').unwrap_or((what, ""));
    let (tool, of) = (tool.trim(), of.trim());
    let is_tool = tool.starts_with(|c: char| c.is_ascii_uppercase()) || tool.starts_with("mcp__");
    if !is_tool || tool.contains(char::is_whitespace) {
        return None;
    }
    let file = || {
        let name = of.rsplit('/').next().unwrap_or_default();
        line(name).map_or_else(|| "a file".into(), |n| cut(&n))
    };
    Some(match tool {
        "Bash" | "PowerShell" => match program(of) {
            Some(p) => format!("Wants to run {p}"),
            None => "Wants to run a command".into(),
        },
        "Edit" | "MultiEdit" | "NotebookEdit" => format!("Wants to edit {}", file()),
        "Write" => format!("Wants to write {}", file()),
        "Read" => format!("Wants to read {}", file()),
        "WebFetch" => match host(of) {
            Some(h) => format!("Wants to open {h}"),
            None => "Wants to open a web page".into(),
        },
        "WebSearch" => "Wants to search the web".into(),
        "ExitPlanMode" => "Wants you to approve its plan".into(),
        _ => match tool.strip_prefix("mcp__").and_then(|t| t.split_once("__")) {
            Some((server, name)) => line(&format!("Wants to use {name} of {server}"))?,
            None => format!("Wants to use {tool}"),
        },
    })
}

/// The host of `url`, without a name and password before it.
fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':');
    (!host.is_empty() && host.chars().all(plain)).then(|| host.to_owned())
}

/// Programs whose first word says what they do.
const WITH_VERB: [&str; 18] = [
    "adb",
    "brew",
    "bun",
    "cargo",
    "claude",
    "docker",
    "gcloud",
    "gh",
    "git",
    "go",
    "kubectl",
    "launchctl",
    "npm",
    "pip",
    "pnpm",
    "pooltime",
    "systemctl",
    "yarn",
];

/// The program that `command` starts with, after the folder and variables it sets: `git push`, and
/// `git push and more` where others follow. `None` unless that is sure to be a program: what stands
/// in quotes or is worked out may be a secret.
fn program(command: &str) -> Option<String> {
    let mut rest = command.trim();
    if let Some(after) = rest.strip_prefix("cd ") {
        let (folder, then) = after.split_once("&&")?;
        if folder.contains(['"', '\'', '$', '`', ';', '|', '(']) {
            return None;
        }
        rest = then.trim_start();
    }
    let mut words = rest.split_whitespace().peekable();
    let sets = |w: &str| {
        let name = w.split_once('=').map(|(name, _)| name);
        name.is_some_and(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    };
    while let Some(w) = words.next_if(|w| sets(w) || *w == "sudo") {
        if w.contains(['"', '\'', '$', '`', '\\', '(']) {
            return None;
        }
    }
    let plain = |w: &str| {
        let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+');
        !w.is_empty() && w.len() <= 40 && w.chars().all(ok) && redact(w) == w
    };
    let first = words.next()?;
    let name = first.rsplit('/').next().filter(|n| plain(n))?;
    let verb = words.next().filter(|w| {
        let word = w.chars().all(|c| c.is_ascii_lowercase() || c == '-');
        WITH_VERB.contains(&name) && word && !w.starts_with('-') && plain(w)
    });
    let said = match verb {
        Some(v) => format!("{name} {v}"),
        None => name.to_owned(),
    };
    // Also where such a sign only stands in a quote: more than is sure is not said.
    Some(
        match rest.contains(['|', ';', '&', '`', '\n']) || rest.contains("$(") {
            true => format!("{said} and more"),
            false => said,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{Asked, SessionBoard, SessionInfo, SessionState};

    fn at(needs: &str) -> FleetSession {
        FleetSession {
            machine: "mini-1".into(),
            info: SessionInfo {
                state: SessionState::Blocked,
                needs: Some(needs.into()),
                ..SessionInfo::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn says(needs: &str) -> String {
        ask(&at(needs)).unwrap_or_default()
    }

    #[test]
    fn a_question_is_said_without_its_options() {
        for (needs, said) in [
            ("answer: Which one? (A · B)", "Which one?"),
            (
                "answer: Which one (of two)? (A (Recommended) · B)",
                "Which one (of two)?",
            ),
            ("answer: Which one?", "Which one?"),
            ("answer: (A · B)", "(A · B)"),
            ("answer: Odd) one", "Odd) one"),
            (
                "add notes on the mocks\nor approve them",
                "Add notes on the mocks or approve them",
            ),
            ("approve the plan", "Approve the plan"),
        ] {
            assert_eq!(says(needs), said, "{needs}");
        }
        assert_eq!(ask(&at("")), None);
    }

    #[test]
    fn the_dialogs_own_words_and_how_many_more() {
        let mut s = at("answer: Which one? (A · B)");
        let asked = |more| Asked {
            text: "Which of these (all)?".into(),
            more,
        };
        s.info.asked = Some(asked(0));
        assert_eq!(ask(&s).unwrap(), "Which of these (all)?");
        s.info.asked = Some(asked(2));
        assert_eq!(ask(&s).unwrap(), "Which of these (all)? +2 more");
    }

    #[test]
    fn a_board_says_its_first_question() {
        let mut s = at("something Claude Code read in its text");
        s.info.board = Some(SessionBoard {
            live: true,
            waiting: 3,
            asks: Some("Build the card like this?".into()),
            ..SessionBoard::default()
        });
        assert_eq!(ask(&s).unwrap(), "Build the card like this? +2 more");
        // An agent from before says only how many there are.
        s.info.board.as_mut().unwrap().asks = None;
        assert_eq!(ask(&s), None);
    }

    #[test]
    fn a_long_question_keeps_the_sentence_that_asks() {
        let before = "The import has been running for a while now and it is slow. ".repeat(6);
        let said = says(&format!(
            "answer: {before}It is at half. Do I stop it? (Yes · No)"
        ));
        assert!(said.ends_with("It is at half. Do I stop it?"), "{said}");
        assert!(said.starts_with("The import"), "whole sentences: {said}");
        assert!(said.chars().count() <= MAX, "{said}");
        let said = says(&format!("answer: {}?", "word ".repeat(100)));
        assert!(
            said.ends_with("word…") && said.chars().count() <= MAX,
            "{said}"
        );
        // However many more there are, that shows.
        let mut s = at("answer: x");
        s.info.asked = Some(Asked {
            text: "wörd ".repeat(190),
            more: 3,
        });
        assert!(ask(&s).unwrap().ends_with("wörd… +3 more"));
    }

    #[test]
    fn a_prompt_names_what_it_is_for_and_no_arguments() {
        for (needs, said) in [
            (
                "approve Bash: git push origin main",
                "Wants to run git push",
            ),
            (
                "approve Bash: cd ~/work/shop && git push -f",
                "Wants to run git push",
            ),
            (
                "approve Bash: git push && rm -rf build",
                "Wants to run git push and more",
            ),
            ("approve Bash: git -C /x push", "Wants to run git"),
            (
                "approve Bash: /usr/bin/python3 -c 'x'",
                "Wants to run python3",
            ),
            ("approve Bash: A=1 sudo rm -rf /srv", "Wants to run rm"),
            (
                "approve Bash: A=\"my hunter2 is\" deploy",
                "Wants to run a command",
            ),
            (
                "approve Bash: A=$(cat hunter2) deploy",
                "Wants to run a command",
            ),
            (
                "approve Bash: cd \"a && hunter2\" && x",
                "Wants to run a command",
            ),
            ("approve Bash: ghp_FAKEFAKEFAKE", "Wants to run a command"),
            ("approve Bash: echo hunter2", "Wants to run echo"),
            ("approve Bash: mysql -phunter2 shop", "Wants to run mysql"),
            ("approve Bash", "Wants to run a command"),
            (
                "approve Edit: /home/me/shop/src/app.rs",
                "Wants to edit app.rs",
            ),
            ("approve Write: notes.md", "Wants to write notes.md"),
            ("approve Read:", "Wants to read a file"),
            (
                "approve WebFetch: https://me:hunter2@example.com/a?token=x",
                "Wants to open example.com",
            ),
            ("approve WebFetch: hunter2", "Wants to open a web page"),
            ("approve WebSearch: hunter2", "Wants to search the web"),
            (
                "approve mcp__tracker__add_comment: hunter2",
                "Wants to use add_comment of tracker",
            ),
            ("approve ExitPlanMode", "Wants you to approve its plan"),
            ("approve Skill: hunter2", "Wants to use Skill"),
        ] {
            assert_eq!(says(needs), said, "{needs}");
        }
    }

    #[test]
    fn a_result_is_its_first_sentences() {
        let mut s = at("");
        s.info.state = SessionState::Done;
        assert_eq!(result(&s), None);
        s.info.detail = Some("tests green; merged".into());
        assert_eq!(result(&s).unwrap(), "tests green; merged");
        s.info.result = Some(format!(
            "Merged and released.\n{}",
            "Then more. ".repeat(40)
        ));
        let said = result(&s).unwrap();
        assert!(
            said.starts_with("Merged and released. Then more."),
            "{said}"
        );
        assert!(
            said.ends_with("more.") && said.chars().count() <= MAX,
            "{said}"
        );
    }

    #[test]
    fn nothing_secret_or_hidden_is_said() {
        let pem = "-----BEGIN RSA PRIVATE KEY-----\nFAKEFAKE";
        for (text, said) in [
            ("Use token=FAKE1234?", "Use token=•••?"),
            ("Is ghp_FAKEFAKEFAKE yours?", "Is ghp_••• yours?"),
            (&format!("This one: {pem}"), "This one: •••"),
            ("See /home/someone/work/plan.md?", "See plan.md?"),
            ("Pick\u{202E} one\u{7}?", "Pick one ?"),
        ] {
            assert_eq!(says(&format!("answer: {text}")), said);
        }
        assert_eq!(line(" \n\u{200B}"), None);
    }
}
