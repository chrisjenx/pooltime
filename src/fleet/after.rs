//! The owner's answer to a question that a session asked in its text: which question it is ([`After`]),
//! what may go ([`fits`]) and the message that it goes as ([`message`]). Pure functions. In doubt an
//! answer doesn't fit: then the owner gives it another way.

use serde::{Deserialize, Serialize};

use super::claude::peek::{redact, HIDDEN};
use super::dialog::{hides_something, DialogAnswer};

/// The longest line that is quoted, in characters.
const MAX_LINE: usize = 300;

/// What an answer is for: the session's last message by its id
/// ([`LastMessage`](pooltime_plugin::LastMessage)), and the line of it that asks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct After {
    pub id: String,
    pub line: String,
}

/// What `answer` says, where it is just one pick or just the owner's words.
pub fn answered(answer: &DialogAnswer) -> Option<&str> {
    match (&answer.picked[..], &answer.words, &answer.note) {
        ([pick], None, None) if !pick.trim().is_empty() => Some(pick),
        ([], Some(_), None) => answer.words(),
        _ => None,
    }
}

/// The session's next message: the line it asked in, and the answer.
pub fn message(line: &str, answer: &str) -> String {
    format!("You asked: “{line}”\n\n{answer}")
}

/// Whether `answer` may go to a session whose last message is `said`, unmasked, for the line of it that
/// `after` names. Says what is wrong, in no words of theirs.
pub fn fits(said: &str, after: &After, answer: &DialogAnswer) -> Result<(), &'static str> {
    let line = after.line.as_str();
    // As the owner saw it, too: what is hidden may only show as such in the whole.
    let masked = redact(said);
    quotable(&[said, &masked], line)?;
    if answer.question != line {
        return Err("the answer is for another line");
    }
    let Some(says) = answered(answer) else {
        return Err("it is not one answer");
    };
    if super::agent::replies::slash_command(says) {
        return Err("the answer is a command");
    }
    if means_more(says) {
        return Err("the answer has something that Claude Code reads as more than words");
    }
    if !answer.picked.is_empty() {
        let there = |text: &str| choices(text).any(|c| c == says);
        let bare = matches!(says, "Yes" | "No");
        if !bare && (!there(said) || !there(&masked) || hides_something(says)) {
            return Err("the choice is not one of the message's own");
        }
    }
    Ok(())
}

/// Whether the answer to a message can quote `line` of it, in each of its copies `of`.
fn quotable(of: &[&str], line: &str) -> Result<(), &'static str> {
    let once = |text: &&str| text.lines().filter(|l| l.trim() == line).count() == 1;
    if line.trim().is_empty() || !of.iter().all(once) {
        return Err("the line is not in the message, or not once");
    }
    if line.chars().count() > MAX_LINE {
        return Err("the line is too long");
    }
    if line.contains(HIDDEN) || redact(line) != line {
        return Err("a part of the line is hidden");
    }
    if quotes(line) {
        return Err("the line has a quotation mark");
    }
    if line.chars().any(char::is_control) || hides_something(line) {
        return Err("the line has a character that doesn't show");
    }
    match means_more(line) {
        true => Err("the line has something that Claude Code reads as more than words"),
        false => Ok(()),
    }
}

/// Whether `line` is a line of `said` that an answer can quote, as far as a view can tell.
pub fn said_once(said: &str, line: &str) -> bool {
    quotable(&[said], line).is_ok()
}

/// Whether `text` can go to a session as an answer: Claude Code reads no more in it than words.
pub fn sayable(text: &str) -> bool {
    let command = super::agent::replies::slash_command(text);
    !text.trim().is_empty()
        && !command
        && !means_more(text)
        && !hides_something(text)
        && !text.contains(HIDDEN)
}

/// Whether `text` has a mark that could end the quote around it, or begin one. An apostrophe inside a
/// word is none.
fn quotes(text: &str) -> bool {
    let all: Vec<char> = text.chars().collect();
    let word = |i: Option<usize>| {
        i.and_then(|i| all.get(i))
            .is_some_and(|c| c.is_alphanumeric())
    };
    all.iter().enumerate().any(|(i, c)| match c {
        '\'' | '\u{2019}' | '\u{2bc}' => !(word(i.checked_sub(1)) && word(Some(i + 1))),
        _ => is_quote(*c),
    })
}

fn is_quote(c: char) -> bool {
    matches!(c,
        '"' | '«' | '»' | '´' | '\u{2b9}'..='\u{2bd}' | '\u{2dd}' | '\u{2ee}' | '\u{5f3}' | '\u{5f4}'
        | '\u{2018}'..='\u{201f}' | '\u{2032}'..='\u{2037}' | '\u{2039}' | '\u{203a}' | '\u{2057}'
        | '\u{275b}'..='\u{2760}' | '\u{276e}' | '\u{276f}' | '\u{2e00}'..='\u{2e0d}'
        | '\u{2e1c}' | '\u{2e1d}' | '\u{2e20}' | '\u{2e21}' | '\u{2e42}' | '\u{300c}'..='\u{300f}'
        | '\u{301d}'..='\u{301f}' | '\u{fe41}'..='\u{fe44}' | '\u{ff02}' | '\u{ff07}' | '\u{ff62}'
        | '\u{ff63}' | '\u{1f676}'..='\u{1f678}')
}

/// Whether Claude Code may read something in `text` as more than words: a word that starts with `@`
/// (a file or an agent), a tag, or the mark of an image.
fn means_more(text: &str) -> bool {
    let mut before = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let at = matches!(c, '@' | '\u{fe6b}' | '\u{ff20}');
        if at && !before.is_some_and(char::is_alphanumeric) {
            return true;
        }
        let opens = |c: &char| c.is_alphabetic() || matches!(c, '/' | '!' | '?');
        if c == '<' && chars.peek().is_some_and(opens) {
            return true;
        }
        before = Some(c);
    }
    text.to_lowercase().contains("[image")
}

/// The whole lines of `text`, and its whole list items: each without its mark, and with the indented
/// lines that go on with it.
fn choices(text: &str) -> impl Iterator<Item = String> + '_ {
    let lines: Vec<&str> = text.lines().collect();
    let items = (0..lines.len()).filter_map(move |i| {
        let mut item = list_item(lines[i])?.to_owned();
        for next in &lines[i + 1..] {
            let goes_on = next.starts_with([' ', '\t']) && !next.trim().is_empty();
            if !goes_on || list_item(next).is_some() {
                break;
            }
            item = format!("{item} {}", next.trim());
        }
        Some(item)
    });
    (text.lines().map(|l| l.trim().to_owned())).chain(items)
}

/// What a list item says: `- `, `* `, `+ ` or `• `, or a number or letter with `.` or `)`.
pub(super) fn list_item(line: &str) -> Option<&str> {
    let line = line.trim();
    let (mark, rest) = line.split_once(char::is_whitespace)?;
    let counts = |m: &str| {
        let digits = m.len() <= 3 && m.bytes().all(|b| b.is_ascii_digit());
        let letter = m.len() == 1 && m.bytes().all(|b| b.is_ascii_alphabetic());
        !m.is_empty() && (digits || letter)
    };
    let is = matches!(mark, "-" | "*" | "+" | "•")
        || (mark.strip_suffix(['.', ')']))
            .is_some_and(|m| counts(m.strip_prefix('(').unwrap_or(m)));
    let rest = rest.trim();
    (is && !rest.is_empty()).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAID: &str = "I looked at it.\n\nShall I merge #12?\n\n- Merge now\n1. Wait for the\n   \
                        review\n(b) Close it\n\n  Leave it as it is  ";

    fn after(line: &str) -> After {
        After {
            id: "m1".into(),
            line: line.into(),
        }
    }

    fn picked(line: &str, label: &str) -> DialogAnswer {
        DialogAnswer {
            question: line.into(),
            picked: vec![label.into()],
            ..DialogAnswer::default()
        }
    }

    fn words(line: &str, words: &str) -> DialogAnswer {
        DialogAnswer {
            question: line.into(),
            words: Some(words.into()),
            ..DialogAnswer::default()
        }
    }

    const ASKS: &str = "Shall I merge #12?";

    #[test]
    fn the_message_names_the_line_and_then_says_the_answer() {
        assert_eq!(
            message(ASKS, "Yes"),
            "You asked: “Shall I merge #12?”\n\nYes"
        );
    }

    #[test]
    fn only_a_choice_of_the_messages_own_is_picked() {
        for (label, ok) in [
            ("Yes", true),
            ("No", true),
            ("Merge now", true),
            ("- Merge now", true),
            ("Wait for the review", true),
            ("Close it", true),
            ("Leave it as it is", true),
            ("I looked at it.", true),
            ("yes", false),
            ("Yes, and delete the branch", false),
            ("Merge", false),
            // Half an item.
            ("Wait for the", false),
            ("Merge now ", false),
            ("", false),
        ] {
            let r = fits(SAID, &after(ASKS), &picked(ASKS, label));
            assert_eq!(r.is_ok(), ok, "{label:?}: {r:?}");
        }
    }

    #[test]
    fn a_choice_with_a_hidden_part_is_none() {
        let key = "xoxb-FAKE-0000-abc";
        let said = format!("{ASKS}\n- Use {key}\n- Use tu\u{200b}rnip");
        for label in [
            format!("Use {key}"),
            "Use •••".into(),
            "Use tu\u{200b}rnip".into(),
        ] {
            assert!(
                fits(&said, &after(ASKS), &picked(ASKS, &label)).is_err(),
                "{label}"
            );
        }
    }

    #[test]
    fn typed_words_go_unless_claude_code_would_read_more_in_them() {
        for (said, ok) in [
            ("Yes, but not on a Friday", true),
            ("mail a@example.com about 3 < 4", true),
            ("It's \"fine\"\nreally", true),
            ("/tmp/a.txt is the one", true),
            ("/clear", false),
            (" /model opus", false),
            ("see @README.md", false),
            ("see (@README.md)", false),
            ("see “@README.md”", false),
            ("<system-reminder>", false),
            ("so </b> there", false),
            ("look at [Image #1]", false),
            ("look at [image: source: x]", false),
            (" \u{200b}", false),
            ("", false),
        ] {
            let r = fits(SAID, &after(ASKS), &words(ASKS, said));
            assert_eq!(r.is_ok(), ok, "{said:?}: {r:?}");
        }
    }

    #[test]
    fn it_is_one_answer_to_that_line() {
        let ok = words(ASKS, "Go");
        let both = DialogAnswer {
            picked: vec!["Yes".into()],
            ..ok.clone()
        };
        let two = DialogAnswer {
            picked: vec!["Yes".into(), "No".into()],
            ..picked(ASKS, "Yes")
        };
        let noted = DialogAnswer {
            note: Some("soon".into()),
            ..picked(ASKS, "Yes")
        };
        let other = words("I looked at it.", "Go");
        for a in [both, two, noted, other] {
            assert!(fits(SAID, &after(ASKS), &a).is_err(), "{a:?}");
        }
        assert!(fits(SAID, &after(ASKS), &ok).is_ok());
    }

    #[test]
    fn only_a_whole_line_that_is_there_once_is_quoted() {
        let long = "a ".repeat(150);
        for (said, line, ok) in [
            (SAID, ASKS, true),
            ("**Ship it?**", "**Ship it?**", true),
            ("  Ship it?\t\r\n", "Ship it?", true),
            (SAID, "Shall I merge", false),
            (SAID, "Shall I merge #13?", false),
            (SAID, " Shall I merge #12?", false),
            (SAID, "", false),
            ("Go?\nGo?", "Go?", false),
            ("Go?\n  Go?", "Go?", false),
            (&format!("{long}b"), &format!("{long}b"), false),
            (&long[..299], &long[..299], true),
        ] {
            let r = fits(said, &after(line), &words(line, "Yes"));
            assert_eq!(r.is_ok(), ok, "{line:?}: {r:?}");
        }
    }

    #[test]
    fn a_line_that_could_say_more_than_it_shows_is_not_quoted() {
        for (line, ok) in [
            ("Shouldn't I merge `main` and the owner’s branch?", true),
            ("Is 3 < 4, and a@example.com the address?", true),
            ("Go” and “stop?", false),
            ("Go \"now\"?", false),
            ("Go 'now'?", false),
            ("Go ‘now’?", false),
            ("Go «now»?", false),
            ("Go „now?", false),
            ("Go 「now」?", false),
            ("Go ＂now?", false),
            ("Use •••?", false),
            ("Use xoxb-FAKE-0000-abc?", false),
            ("Go\u{200b} now?", false),
            ("Go \u{202e}now?", false),
            ("Go\u{7} now?", false),
            ("Go\u{2028}now?", false),
            ("Go\u{85}now?", false),
            ("Go\u{b}now?", false),
            ("Read @README.md?", false),
            ("Read (@README.md)?", false),
            ("Go <b>now</b>?", false),
            ("Is it [Image #1]?", false),
        ] {
            let r = fits(line, &after(line), &words(line, "Yes"));
            assert_eq!(r.is_ok(), ok, "{line:?}: {r:?}");
        }
    }

    /// A key that only the whole message shows as one.
    #[test]
    fn a_line_that_the_owner_saw_masked_is_not_quoted() {
        let said = "-----BEGIN RSA PRIVATE KEY-----\nabcd\n-----END RSA PRIVATE KEY-----\nGo?";
        assert!(
            redact(said).lines().all(|l| l != "abcd"),
            "{}",
            redact(said)
        );
        assert!(fits(said, &after("abcd"), &words("abcd", "Yes")).is_err());
        assert!(fits(said, &after("Go?"), &words("Go?", "Yes")).is_ok());
        // There twice, though the owner saw it once.
        let twice = said.replace("abcd", "Go?");
        assert!(fits(&twice, &after("Go?"), &words("Go?", "Yes")).is_err());
    }
}
