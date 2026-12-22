//! What a judge's answer rests on: a standing rule, or the owner's own earlier words, quoted.
//! Only a quote that code has found where it is said to be lets the assistant answer by itself:
//! the server looks a rule up in the profile's rules file, the agent looks the owner's words up
//! in the session's transcript and memory ([`crate::fleet::agent::grounds`]).
//!
//! A quote counts only as whole sentences: "merge it" is not what "don't merge it" says.

use serde::{Deserialize, Deserializer, Serialize};

/// Where the quote is from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A standing rule, whole, from the profile's rules file.
    Rule,
    /// Something the owner typed earlier in this session.
    Said,
    /// A decision of the owner's in the project's memory.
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
}

/// Grounds of a shape this version doesn't know are none: they never cost the verdict.
pub fn or_none<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Grounds>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// Words must say more than "yes" or "do it" to name a decision.
const MIN_WORDS: usize = 3;

struct Word {
    text: String,
    /// It starts a sentence.
    starts: bool,
    /// It ends one.
    ends: bool,
}

fn bullet(w: &str) -> bool {
    matches!(w, "-" | "*" | "+" | "\u{2022}" | ">" | "[ ]" | "[x]") || w.chars().all(|c| c == '#')
}

/// Short forms whose full stop ends no sentence.
const SHORT: &[&str] = &[
    "e.g.", "(e.g.", "i.e.", "(i.e.", "vs.", "no.", "approx.", "etc.",
];

/// The words of `text` without list marks and markdown's emphasis. A sentence ends at `.`, `!` or
/// `?`, a blank line, a list item, and with `lines` at the end of each line.
fn words(text: &str, lines: bool) -> Vec<Word> {
    const CLOSERS: &[char] = &['"', '\'', '\u{201D}', '\u{2019}', ')', ']'];
    let mut out: Vec<Word> = Vec::new();
    let mut fresh = true;
    for line in text.lines() {
        let line = line.trim();
        let first = line.split_whitespace().next().unwrap_or("");
        if lines || first.is_empty() || bullet(first) {
            fresh = true;
        }
        for raw in line.split_whitespace() {
            if bullet(raw) {
                continue;
            }
            let w: String = raw.chars().filter(|c| !matches!(c, '*' | '`')).collect();
            if w.is_empty() {
                continue;
            }
            if fresh {
                if let Some(last) = out.last_mut() {
                    last.ends = true;
                }
            }
            let ends = w.trim_end_matches(CLOSERS).ends_with(['.', '!', '?'])
                && !SHORT.contains(&w.to_lowercase().as_str());
            out.push(Word {
                text: w,
                starts: fresh,
                ends,
            });
            fresh = ends;
        }
    }
    if let Some(last) = out.last_mut() {
        last.ends = true;
    }
    out
}

/// The words of a quote: without the marks put around it, or a stop at its end.
fn quoted(quote: &str) -> Vec<String> {
    const AROUND: &[char] = &['"', '\u{201C}', '\u{201D}', ' ', '\n'];
    words(quote.trim_matches(AROUND), false)
        .into_iter()
        .map(|w| w.text)
        .collect()
}

/// Whether two words are the same; the last of a quote may lack its full stop.
fn same_word(a: &str, b: &str, last: bool) -> bool {
    let bare = |w: &str| w.trim_end_matches(['.', '!', '"', '\u{201D}']).to_owned();
    a == b || (last && bare(a) == bare(b))
}

/// Whether `text` says enough to name a decision: "Small follow-ups." names none.
pub fn names_something(text: &str) -> bool {
    words(text, false).len() >= MIN_WORDS
}

/// Whether `quote` is all of `text`, word for word.
pub fn is_whole(text: &str, quote: &str) -> bool {
    let (t, q) = (words(text, false), quoted(quote));
    !q.is_empty()
        && t.len() == q.len()
        && (t.iter().zip(&q).enumerate()).all(|(n, (a, b))| same_word(&a.text, b, n + 1 == q.len()))
}

/// Whether `quote` is one or more whole sentences of `text`, word for word, and long enough to
/// name a decision. With `lines`, a line end ends a sentence too (typed messages; not files that
/// wrap their text).
pub fn holds(text: &str, quote: &str, lines: bool) -> bool {
    let q = quoted(quote);
    if q.len() < MIN_WORDS {
        return false;
    }
    let t = words(text, lines);
    t.windows(q.len()).any(|w| {
        w[0].starts
            && w[w.len() - 1].ends
            && (w.iter().zip(&q).enumerate())
                .all(|(n, (a, b))| same_word(&a.text, b, n + 1 == q.len()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_is_whole_sentences_word_for_word() {
        let said = "Use region B for the shop. Don't merge it before the photos are in\n\
                    - Keep the old  colour\nand then stop?";
        for yes in [
            "Use region B for the shop.",
            "Use region B for the shop",
            "\"Use region B for the shop.\"",
            "Don't merge it before the photos are in",
            "Keep the old colour",
            "Use region B for the shop. Don't merge it before the photos are in",
        ] {
            assert!(holds(said, yes, true), "{yes}");
        }
        for no in [
            // Cut out of a sentence it turns around.
            "merge it before the photos are in",
            "Don't merge it",
            "Use region B",
            // Not its words.
            "Use region A for the shop.",
            "use region B for the shop.",
            // Joined, or too short to name anything.
            "Use region B for the shop. Keep the old colour",
            "then stop",
            "",
            "...",
        ] {
            assert!(!holds(said, no, true), "{no}");
        }
    }

    #[test]
    fn a_short_form_ends_no_sentence() {
        let said = "Never touch it, i.e. merge the open one yourself.";
        assert!(!holds(said, "merge the open one yourself.", true));
        assert!(holds(said, said, true));
    }

    #[test]
    fn a_wrapped_file_does_not_end_a_sentence_at_its_line_ends() {
        let memory = "# Shop\n\nThe owner decided: never\nuse region B for it. **Photos** stay \
                      `square`.\n";
        assert!(!holds(memory, "use region B for it.", false));
        assert!(holds(
            memory,
            "The owner decided: never use region B for it.",
            false
        ));
        assert!(holds(memory, "Photos stay square.", false));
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
