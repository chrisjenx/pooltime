//! What a push says a session needs, or came to, in the session's own words: only with
//! `include_names` ([`super::Notice::of`]). One line with credentials masked, short enough to read
//! on a lock screen. Of a command only the program is named, as its arguments may hold anything.

use crate::fleet::asking::sentences;
use crate::fleet::claude::peek::{redact, HIDDEN};
use crate::fleet::proto::{hides, FleetSession, SessionState, SessionStatus};
use crate::fleet::stall::speaks_of_approval;
use crate::fleet::{dialog, guess};

use super::watch;

/// The most characters of a question or a result.
const MAX: usize = 200;

/// The most characters a phone shows of a text while it is folded, about.
const FOLDED: usize = 45;

/// What the session waits for: its own question or prompt, else the first on its board, and how many
/// more there are. `None` where nobody knows, or another session has it.
pub fn ask(s: &FleetSession) -> Option<String> {
    let board = s.info.board.as_ref().filter(|b| b.live && b.waiting > 0);
    let listed = board.map_or(0, |b| b.waiting);
    if !watch::needs_input(s) {
        return question(board?.asks.as_deref()?, listed - 1);
    }
    let needs = s.info.needs.as_deref().unwrap_or_default().trim();
    let approve = needs.strip_prefix("approve ");
    let at_line = dialog::is_line(needs);
    let by_word = (s.info.waiting_for.as_deref()).is_some_and(speaks_of_approval);
    let waits = s.info.status == Some(SessionStatus::Waiting);
    // In doubt it is a prompt, as `covers::wait` has it: those may show a command.
    if by_word || (waits && !at_line) || approve.is_some_and(names_tool) {
        let wants = approve.and_then(wants);
        // Without either word it may also be a sign-in, or some other choice.
        let asks = by_word || approve.is_some();
        let wants = wants.or_else(|| asks.then(|| "Needs your approval".into()))?;
        return Some(match listed {
            0 => wants,
            1 => format!("{wants} +1 question"),
            n => format!("{wants} +{n} questions"),
        });
    }
    if at_line {
        return match &s.info.asked {
            Some(a) => question(&a.text, a.more.saturating_add(listed)),
            None => question(without_options(needs), listed),
        };
    }
    // Claude Code's own words, which start small.
    let mut text = needs.to_owned();
    let word = text.split(' ').next().unwrap_or_default();
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_lowercase()) {
        text.replace_range(..1, &text[..1].to_ascii_uppercase());
    }
    question(&text, listed)
}

/// A question of an assistant's list.
pub fn asked(text: &str) -> Option<String> {
    question(text, 0)
}

/// What the finished session came to. Of one that failed only its state: a result may be of the turn
/// before.
pub fn result(s: &FleetSession) -> Option<String> {
    let of_turn = (s.info.result.as_ref()).filter(|_| s.info.state != SessionState::Failed);
    start(&line(of_turn.or(s.info.detail.as_ref())?)?)
}

/// `text` on one line, as anybody may see it over the owner's shoulder.
pub fn line(text: &str) -> Option<String> {
    // First as it will read: a credential may have a line end or something unseen in it.
    let shown: String = (text.chars().filter(|c| !hides(*c)))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut one = without_logins(&redact(&one));
    // A key block that was cut off before its end isn't one to `redact`.
    let key = one.match_indices("-----BEGIN ").find(|(at, begin)| {
        let rest = &one[at + begin.len()..];
        let kind = rest.split("-----").next().unwrap_or_default();
        let ends = rest
            .split_once("-----END ")
            .is_some_and(|(_, e)| e.contains("-----"));
        kind.contains("PRIVATE KEY") && !ends
    });
    if let Some((at, _)) = key {
        one.truncate(at);
        one.push_str(HIDDEN);
    }
    let one = guess::no_home_paths(&one);
    (!one.is_empty()).then_some(one)
}

/// `text` with the password masked in each address like `scheme://name:password@host`.
fn without_logins(text: &str) -> String {
    let word = |w: &str| {
        let (scheme, rest) = w.split_once("://")?;
        let (login, host) = rest.rsplit_once('@')?;
        let (name, _) = login.split_once(':')?;
        Some(format!("{scheme}://{name}:{HIDDEN}@{host}"))
    };
    let words = text
        .split(' ')
        .map(|w| word(w).unwrap_or_else(|| w.to_owned()));
    words.collect::<Vec<_>>().join(" ")
}

fn counted(said: String, more: u32) -> String {
    match more {
        0 => said,
        n => format!("{said} +{n} more"),
    }
}

/// The sentences of `all`, which is [`line`] of `text`: a line end in that ends one too.
fn parts<'a>(text: &str, all: &'a str) -> Vec<&'a str> {
    let mut lines = Vec::new();
    let mut rest = all;
    // From the end, as far as the lines read by themselves as they do in the whole.
    for l in text.lines().rev().filter_map(line) {
        let Some(before) = rest.strip_suffix(l.as_str()) else {
            break;
        };
        lines.push(&rest[before.len()..]);
        rest = before.trim_end();
    }
    lines.push(rest);
    let said = lines.into_iter().rev();
    said.flat_map(|l| sentences(l).into_iter().map(|r| l[r].trim()))
        .filter(|s| !s.is_empty())
        .collect()
}

/// `text`, and how many `more` there are. One too long for a folded notification starts with the
/// sentence that asks, or the several in a row, and goes on with what fits of the rest.
fn question(text: &str, more: u32) -> Option<String> {
    let all = line(text)?;
    let said = parts(text, &all);
    let asks = |s: &&str| s.trim_end_matches(['"', ')', '*']).ends_with(['?', '？']);
    let last = said.iter().rposition(asks);
    let (Some(last), true) = (last, all.chars().count() > FOLDED) else {
        return Some(counted(cut(&all), more));
    };
    let run = said[..last].iter().rev().take_while(|s| asks(s)).count();
    let first = last - run;
    let ask = cut(&said[first..=last].join(" "));
    let room = MAX.saturating_sub(ask.chars().count() + 3);
    let mut around = String::new();
    // What comes after it, then the nearest before it.
    for (at, s) in said.iter().enumerate().rev() {
        if (first..=last).contains(&at) {
            continue;
        }
        let longer = format!("{s} {around}").trim_end().to_owned();
        if longer.chars().count() <= room {
            around = longer;
        } else if at < first {
            break;
        }
    }
    let ask = counted(ask, more);
    Some(match around.is_empty() {
        true => ask,
        false => format!("{ask} · {around}"),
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

/// Claude Code's line of a dialog without what it puts around the question:
/// `answer: Which one? (A · B)`.
fn without_options(line: &str) -> &str {
    let line = line.trim().trim_start_matches(dialog::LINE).trim();
    let mut depth = 0;
    for (at, c) in line.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            let (asks, options) = (line[..at].trim_end(), &line[at..]);
            let are = options.contains(" · ") || options.contains(" / ");
            return if asks.is_empty() || !are { line } else { asks };
        }
    }
    line
}

/// Tools that Claude Code asks to use, to tell its line of a prompt from a session's words.
const TOOLS: [&str; 13] = [
    "Bash",
    "PowerShell",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Write",
    "Read",
    "WebFetch",
    "WebSearch",
    "ExitPlanMode",
    "Skill",
    "Glob",
    "Grep",
];

fn names_tool(what: &str) -> bool {
    let tool = what.split(':').next().unwrap_or_default().trim();
    TOOLS.contains(&tool) || (tool.starts_with("mcp__") && !tool.contains(' '))
}

/// What a permission prompt is for, from Claude Code's `<tool>: <what>`. `None` when that names no
/// tool.
fn wants(what: &str) -> Option<String> {
    let (tool, of) = what.split_once(':').unwrap_or((what, ""));
    let (tool, of) = (tool.trim(), of.trim());
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    if tool.is_empty() || !tool.chars().all(plain) || redact(tool) != tool {
        return None;
    }
    let file = || {
        let (folder, name) = of.rsplit_once('/').unwrap_or(("", of));
        // `/Users/me` names only the owner.
        let named = line(name).filter(|_| !["/Users", "/home"].contains(&folder));
        named.map_or_else(|| "a file".into(), |n| cut(&n))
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
            Some((server, name)) => cut(&format!("Wants to use {name} of {server}")),
            None => cut(&format!("Wants to use {tool}")),
        },
    })
}

/// The host of `url`, without a name and password before it. `None` when it isn't sure which part
/// that is.
fn host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let at = rest.split(['/', '?', '#']).next()?;
    let host = at.rsplit('@').next()?;
    let (name, port) = host.split_once(':').unwrap_or((host, ""));
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
    let sure =
        !name.is_empty() && name.chars().all(plain) && port.chars().all(|c| c.is_ascii_digit());
    // A password may have a `/` in it: then the host only comes after the `@`.
    let split = host.contains(':') && rest[at.len()..].contains('@');
    (sure && !split).then(|| host.to_owned())
}

/// Programs whose first word says what they do.
const WITH_VERB: [&str; 17] = [
    "adb",
    "brew",
    "bun",
    "cargo",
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

/// Words of the shell itself: no program.
const SYNTAX: [&str; 7] = ["for", "while", "until", "if", "case", "select", "function"];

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
    let name = first
        .rsplit('/')
        .next()
        .filter(|n| plain(n) && !SYNTAX.contains(n))?;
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
                "answer: Keep the old one (or not)",
                "Keep the old one (or not)",
            ),
            ("answer: iPhone or iPad?", "iPhone or iPad?"),
            ("approve PR", "Approve PR"),
            (
                "approve Release: 2.0 or wait?",
                "Approve Release: 2.0 or wait?",
            ),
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
    fn its_own_question_counts_those_on_its_board() {
        let mut s = at("answer: Which one? (A · B)");
        s.info.board = Some(SessionBoard {
            live: true,
            waiting: 2,
            asks: Some("Build it?".into()),
            ..SessionBoard::default()
        });
        assert_eq!(ask(&s).unwrap(), "Which one? +2 more");
        s.info.needs = Some("approve Bash: git push".into());
        assert_eq!(ask(&s).unwrap(), "Wants to run git push +2 questions");
    }

    #[test]
    fn a_long_question_starts_with_the_sentence_that_asks() {
        let said = says(
            "answer: The import is at half. It is slow. Do I stop it and start over? (Yes · No)",
        );
        assert_eq!(
            said,
            "Do I stop it and start over? · The import is at half. It is slow."
        );
        // Short ones stay as they are.
        assert_eq!(
            says("answer: It is slow. Do I stop it?"),
            "It is slow. Do I stop it?"
        );
        let before = "The import has been running for a while now and it is slow. ".repeat(6);
        let said = says(&format!(
            "answer: {before}It is at half. Do I stop it? (Yes · No)"
        ));
        assert!(said.starts_with("Do I stop it? · The import has"), "{said}");
        assert!(said.ends_with("slow. It is at half."), "{said}");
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
        s.info.asked = Some(Asked {
            text: "The import is at half and slow. Do I stop it?".repeat(2),
            more: 1,
        });
        assert!(ask(&s).unwrap().starts_with("Do I stop it? +1 more · "));
    }

    #[test]
    fn questions_in_a_row_stay_together_and_a_line_end_ends_one() {
        for (needs, said) in [
            (
                "Should I merge this PR now? Or wait for the review to finish first?",
                "Should I merge this PR now? Or wait for the review to finish first?",
            ),
            (
                "It is slow. Do I stop the import that is at half? Or let it run on? Tell me.",
                "Do I stop the import that is at half? Or let it run on? · It is slow. Tell me.",
            ),
            (
                "The index is stale\n\n- rebuild it\n- keep it\nWhich one do you want?",
                "Which one do you want? · The index is stale rebuild it keep it",
            ),
        ] {
            assert_eq!(says(&format!("answer: {needs}")), said);
        }
        let long = format!("{}\n- a\n- b\nWhich one?", "lead up ".repeat(60));
        assert!(says(&format!("answer: {long}")).starts_with("Which one? · "));
    }

    #[test]
    fn at_a_prompt_nothing_but_its_kind_is_said() {
        for needs in [
            "approve linear - create_issue (MCP): title hunter2",
            "approve AKIAFAKEFAKE1234: x",
            "answer: Which one did you want? (A · B)",
            "",
        ] {
            let mut s = at(needs);
            s.info.waiting_for = Some("permission prompt".into());
            assert_eq!(ask(&s).unwrap(), "Needs your approval", "{needs}");
        }
        let mut s = at("approve bash: mysql -phunter2");
        s.info.status = Some(SessionStatus::Waiting);
        assert_eq!(ask(&s).unwrap(), "Wants to use bash");
        s.info.needs = Some("choose: hunter2".into());
        assert_eq!(ask(&s), None);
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
                "approve Bash: for f in a; do x; done",
                "Wants to run a command",
            ),
            ("approve Bash: claude hunter", "Wants to run claude"),
            ("approve Read: /home/me", "Wants to read a file"),
            (
                "approve WebFetch: https://me:hunt/er2@example.com/a",
                "Wants to open a web page",
            ),
            (
                "approve WebFetch: https://example.com:8080/@me",
                "Wants to open a web page",
            ),
            (
                "approve WebFetch: https://example.com/@me",
                "Wants to open example.com",
            ),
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
            (
                &format!("This one: {pem}\n-----END RSA PRIV"),
                "This one: •••",
            ),
            (
                "Is this the password:\nhunter2 right?",
                "Is this the password: ••• right?",
            ),
            ("API_KEY =\n  hunter2?", "API_KEY = •••?"),
            ("tok\u{200B}en=hunter2?", "token=•••?"),
            (
                "Use db://me:hunter2@db.example.com/shop?",
                "Use db://me:•••@db.example.com/shop?",
            ),
            ("See /home/me/work/plan.md?", "See plan.md?"),
            ("Pick\u{202E} one\u{7}?", "Pick one ?"),
        ] {
            assert_eq!(says(&format!("answer: {text}")), said);
        }
        assert_eq!(line(" \n\u{200B}"), None);
    }
}
