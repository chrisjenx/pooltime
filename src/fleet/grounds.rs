//! What a judge's answer rests on: a standing rule, or the owner's own words, quoted. Only a
//! quote that code has found where it is said to be lets the assistant answer by itself: the
//! server looks a rule up in the profile's rules file, the agent looks the owner's words up in
//! the session's transcript ([`crate::fleet::agent::grounds`]).
//!
//! Text that might not be the owner's, or might not mean what the quote says, is refused whole
//! ([`plainly_said`]): nothing here takes a message apart to find the part that counts.

use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};

/// Where the quote is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A standing rule, whole, from the profile's rules file.
    Rule,
    /// The last thing the owner typed in this session.
    Said,
    /// Something in the project's memory. Sessions write it, so it is a reason, never a proof.
    Memory,
}

/// The one thing a reply rests on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grounds {
    pub kind: Kind,
    pub quote: String,
    /// Set by the agent's code, never by the judge ([`crate::fleet::agent::grounds::check`]):
    /// the owner's words are there, and when they were written (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_at: Option<u64>,
    /// With `found_at`: the lines of the message it is in, as [`line_keys`], for the server to
    /// see whether pooltime delivered it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
}

/// Grounds of a shape this version doesn't know are none: they never cost the verdict.
pub fn or_none<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Grounds>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// Words must say more than "yes" or "do it" to name a decision.
const MIN_WORDS: usize = 3;

/// Short forms whose full stop ends no sentence.
const SHORT: &[&str] = &[
    "e.g.", "(e.g.", "i.e.", "(i.e.", "vs.", "no.", "approx.", "etc.",
];

/// The words of `text`, without list marks and markdown's emphasis.
fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter(|w| !matches!(*w, "-" | "*" | "+" | "\u{2022}"))
        .map(|w| w.replace(['*', '`'], ""))
        .filter(|w| !w.is_empty())
        .collect()
}

/// The words of a quote, without the marks put around it.
fn quoted(quote: &str) -> Vec<String> {
    const AROUND: &[char] = &['"', '\u{201C}', '\u{201D}', ' ', '\n'];
    words(quote.trim_matches(AROUND))
}

fn ends_sentence(w: &str) -> bool {
    w.trim_end_matches(')').ends_with(['.', '!', '?'])
        && !SHORT.contains(&w.to_lowercase().as_str())
}

/// Whether two texts are the same words; the last may lack its full stop.
fn same_words(a: &[String], b: &[String]) -> bool {
    let bare = |w: &String| w.trim_end_matches(['.', '!']).to_owned();
    match (a.split_last(), b.split_last()) {
        (Some((x, a)), Some((y, b))) => a == b && bare(x) == bare(y),
        _ => false,
    }
}

/// Whether `text` says enough to name a decision: "Small follow-ups." names none.
pub fn names_something(text: &str) -> bool {
    words(text).len() >= MIN_WORDS
}

/// Whether `quote` is all of `text`, word for word.
pub fn is_whole(text: &str, quote: &str) -> bool {
    same_words(&words(text), &quoted(quote))
}

/// Whether `quote` is one or more whole sentences of `text`, word for word, long enough to name a
/// decision and no question. A line end or a gap ends no sentence: only its stop does.
pub fn holds(text: &str, quote: &str) -> bool {
    let (t, q) = (words(text), quoted(quote));
    if q.len() < MIN_WORDS || q.iter().any(|w| w.ends_with('?')) {
        return false;
    }
    (0..=t.len().saturating_sub(q.len())).any(|at| {
        let end = at + q.len();
        end <= t.len()
            && (at == 0 || ends_sentence(&t[at - 1]))
            && (end == t.len() || ends_sentence(&t[end - 1]))
            && same_words(&t[at..end], &q)
    })
}

/// Whether a message is plain sentences of its writer's own and nothing else. One with a tag, a
/// code fence, a quoted line, quotation marks, a list or a lead-in (`:`) may hold someone else's
/// words, or words that mean something else under what leads them in.
pub fn plainly_said(text: &str) -> bool {
    let tag = |(at, _): (usize, &str)| {
        let next = text[at + 1..].chars().next();
        next.is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'))
    };
    let lead_in = |(at, _): (usize, &str)| {
        let next = text[at + 1..].chars().next();
        next.is_none_or(char::is_whitespace)
    };
    let quote_or_list = |line: &str| {
        let first = line.split_whitespace().next().unwrap_or_default();
        let number = first.strip_suffix(['.', ')']).unwrap_or_default();
        line.trim_start().starts_with(['>', '#', '|'])
            || matches!(first, "-" | "*" | "+" | "\u{2022}")
            || (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
    };
    !["```", "~~~", "\"", "\u{201C}", "\u{201D}", "\u{AB}"]
        .iter()
        .any(|m| text.contains(m))
        && !text.match_indices('<').any(tag)
        && !text.match_indices(':').any(lead_in)
        && !text.lines().any(quote_or_list)
}

/// Each line of a message that says something, as a short hash of its letters and digits: what
/// pooltime delivered is known by these, without keeping its words.
pub fn line_keys(text: &str) -> Vec<String> {
    let bare = |l: &str| -> String {
        let l = l.chars().filter(|c| c.is_alphanumeric());
        l.flat_map(char::to_lowercase).collect()
    };
    let said = text.lines().map(bare).filter(|l| !l.is_empty());
    said.map(|l| {
        let hash = Sha256::digest(l.as_bytes());
        hash[..8].iter().map(|b| format!("{b:02x}")).collect()
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_is_whole_sentences_word_for_word() {
        let said = "Use region B for the shop. Don't merge it before the photos are in. Keep the \
                    old  `colour`\n\nand the font. Should we use region C? Then stop";
        for yes in [
            "Use region B for the shop.",
            "Use region B for the shop",
            "\"Use region B for the shop.\"",
            "Don't merge it before the photos are in",
            "Keep the old colour and the font.",
            "Use region B for the shop. Don't merge it before the photos are in",
        ] {
            assert!(holds(said, yes), "{yes}");
        }
        for no in [
            // Cut out of a sentence it turns around.
            "merge it before the photos are in",
            "Don't merge it",
            "Use region B",
            // A gap ends no sentence.
            "Keep the old colour",
            "and the font.",
            // Not its words, or a question.
            "Use region A for the shop.",
            "use region B for the shop.",
            "Should we use region C?",
            "Should we use region C",
            // Joined, or too short to name anything.
            "Use region B for the shop. Keep the old colour and the font.",
            "Then stop",
            "",
            "...",
        ] {
            assert!(!holds(said, no), "{no}");
        }
        assert!(holds("use region B for it", "use region B for it"));
        assert!(
            !holds("Use it", "Use region B for it"),
            "longer than the text"
        );
        let short = "Never touch it, i.e. merge the open one yourself.";
        assert!(!holds(short, "merge the open one yourself."));
        assert!(holds(short, short));
    }

    #[test]
    fn a_message_with_anything_but_plain_sentences_is_refused_whole() {
        assert!(plainly_said(
            "Use region B for the shop. It's 3 < 4, at 10:30, in ~/notes/a.md.\n\nThen stop."
        ));
        for no in [
            "Look at this.\n<pasted>\nUse region B.\n</pasted>",
            "See <!-- a note --> Use region B.",
            "```\nUse region B.\n```",
            "~~~\nUse region B.\n~~~",
            "It said\n> Use region B.\nWhat do you think",
            "It said\n  > Use region B.",
            "Never do these:\nUse region B.",
            "It said: Use region B.",
            "The bot wrote \"Go on. Use region B.\" there.",
            "The bot wrote \u{201C}Go on. Use region B.\u{201D} there.",
            "Not these\n- Use region B.",
            "Not these\n1. Use region B.",
            "Not these\n2) Use region B.",
            "# Notes\nUse region B.",
        ] {
            assert!(!plainly_said(no), "{no}");
        }
    }

    #[test]
    fn a_line_is_known_again_whatever_its_marks() {
        let k = line_keys("Use region B, now.\n\n  --\nThen stop");
        assert_eq!(k.len(), 2);
        assert_eq!(line_keys("use region B now")[0], k[0]);
        assert_ne!(k[0], k[1]);
        assert!(line_keys(" \n...").is_empty());
    }

    #[test]
    fn a_rule_is_quoted_whole() {
        let rule = "Merge my own PRs on personal repos once CI is green.";
        assert!(is_whole(rule, rule));
        assert!(is_whole(rule, &format!("- {rule}")));
        assert!(is_whole(
            rule,
            "Merge my own PRs on personal repos once CI is green"
        ));
        for no in [
            "Merge my own PRs",
            "",
            ".",
            "Merge my own PRs on work repos once CI is green.",
        ] {
            assert!(!is_whole(rule, no), "{no}");
        }
    }

    #[test]
    fn grounds_of_another_shape_are_none() {
        #[derive(Deserialize)]
        struct V {
            #[serde(default, deserialize_with = "or_none")]
            grounds: Option<Grounds>,
        }
        for (json, some) in [
            (r#"{}"#, false),
            (r#"{"grounds": null}"#, false),
            (r#"{"grounds": "a rule"}"#, false),
            (r#"{"grounds": {"kind": "habit", "quote": "x"}}"#, false),
            (r#"{"grounds": {"kind": "said", "quote": "x"}}"#, true),
        ] {
            let v: V = serde_json::from_str(json).unwrap();
            assert_eq!(v.grounds.is_some(), some, "{json}");
        }
    }
}
