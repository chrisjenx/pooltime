//! What a session asks in a message, for the owner to answer where they are: the line that asks, the choices
//! that the message lists for it, and the rest of it. Pure functions; what may go back as an answer is for
//! [`super::after`] to say.

use std::sync::LazyLock;

use pooltime_plugin::Peek;
use regex::Regex;

use super::after::{list_item as item, said_once, sayable};
use super::stall::{all_asks, question_of};

/// The most choices a list has: a longer one is no list of answers.
const MOST: usize = 9;
/// The longest choice, in characters.
const LONG: usize = 300;

/// What a thing that is to be chosen does, or what is to be done with it.
const VERBS: [&str; 28] = [
    "do", "does", "should", "would", "shall", "can", "could", "may", "will", "is", "are", "goes",
    "go", "fits", "fit", "looks", "look", "works", "work", "comes", "come", "gets", "get", "has",
    "have", "wins", "suits", "belongs",
];

/// A question that plainly wants one of several things, by how it begins. "Shall I do these?" with a list after
/// it wants a yes, whatever words it has in it, and "What do you think?" wants words: a wrong choice would send
/// an answer that the owner didn't mean.
static CHOOSES: LazyLock<Regex> = LazyLock::new(|| {
    let first = r"^(?:(?:so|and|but|now|then|ok|okay)\b[,:]?\s+)?";
    // What it chooses from, in a few words, and then what becomes of that. "Which means I need your OK?" and
    // "Which is why I ask: may I delete both?" choose nothing.
    let verb = VERBS.join("|");
    let which = format!(r"which(?:\s+[\w'’-]+){{0,5}}?\s+(?:{verb})\b");
    // "And which price?"
    let bare = r"which(?:\s+[\w'’-]+){1,3}\W*$";
    let what = r"what\s+(?:would|do)\s+you\s+(?:prefer|choose|pick)\b";
    // "For the start page, which banner should I take?"
    let later = r"[,:]\s+which(?:\s+\w+){0,3}?\s+(?:do|should|would|shall)\s+(?:you|i|we)\b";
    Regex::new(&format!("(?i){first}(?:{which}|{bare}|{what})|{later}")).expect("it is tested")
});
/// One that goes on from what was said, or has a yes-or-no question in it too.
static NO_CHOICE: LazyLock<Regex> = LazyLock::new(|| {
    let lead = r"\bwhich\s+(?:is\s+(?:why|how|what|when|where)|means|brings|leads|leaves|makes)\b";
    let asks = r"[,:;–—-]\s+(?:or\s+|and\s+)?(?:shall|should|may|can|could|do|does|is|are|would|will|ok|okay)\b";
    Regex::new(&format!("(?i){lead}|{asks}")).expect("it is tested")
});
/// Whether `asked` wants several of them: "Which two", "Which banners".
fn several(asked: &str) -> bool {
    const COUNTS: [&str; 8] = [
        "two", "three", "four", "five", "both", "several", "few", "many",
    ];
    let asked = asked.to_lowercase();
    let mut words = asked
        .split_whitespace()
        .skip_while(|w| *w != "which")
        .skip(1);
    let Some(word) = words
        .next()
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
    else {
        return false;
    };
    let plural = word.ends_with('s') && !["ss", "us", "is"].iter().any(|e| word.ends_with(e));
    COUNTS.contains(&word) || word.parse::<u32>().is_ok() || plural && !VERBS.contains(&word)
}
/// What stands over a list of work that is done.
static IS_DONE: LazyLock<Regex> = LazyLock::new(|| {
    let all = "did|deleted|removed|dropped|closed|merged|fixed|finished|done|released|shipped|changed|updated|deployed|renamed|moved|tested|checked";
    Regex::new(&format!(r"(?i)\b(?:{all})\b")).expect("it is tested")
});
/// One that begins like this wants a yes or a no.
static YES_OR_NO: LazyLock<Regex> = LazyLock::new(|| {
    let all = "shall|should|do|does|did|is|are|am|was|were|can|could|may|might|must|will|would|has|have|had|want|ok|okay";
    Regex::new(&format!(
        r"(?i)^(?:(?:so|and|but|now|then)\b[,:]?\s+)?(?:{all})\b"
    ))
    .expect("it is tested")
});
/// One that means the list before it, and nothing else: "Which release should it be in?" or "Which should I do
/// next?" below what was done doesn't.
static OF_THEM: LazyLock<Regex> = LazyLock::new(|| {
    let you =
        r"which (?:one )?(?:do|would) you (?:want|prefer|like)(?: (?:best|better|more|most))?\W*$";
    let them = r"which (?:one )?of (?:these|those|them|the (?:two|three|four|five|six|\d))\b";
    Regex::new(&format!(
        r"(?i)^(?:(?:so|and|now|then)\b[,:]?\s+)?(?:{you}|{them})"
    ))
    .expect("it is tested")
});

/// A message, read for what it asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wrote {
    /// What it asks last, in its own words. `None`: nothing in it asks.
    pub asks: Option<String>,
    /// The whole line that asks, where just one does and an answer can quote it.
    pub line: Option<String>,
    /// The choices it lists for that, each as it stands there, without its mark.
    pub choices: Vec<String>,
    /// All the rest of it.
    pub rest: String,
}

impl Wrote {
    /// What a session that waits with no dialog open asks, as its machine showed it: its last message, or the
    /// earlier one that asked where it said more since (then no line of it can be quoted).
    pub fn of_peek(peek: &Peek) -> Wrote {
        let last = peek.last.as_ref();
        let whole = last.map(|l| Wrote::of(&l.text)).unwrap_or_default();
        // What it said after it asked is shown with that, and an answer isn't to the last message then.
        let before = peek.asks.as_ref().map(|a| a.text.as_str());
        let before = before.filter(|t| whole.asks.is_none() && last.is_none_or(|l| l.text != *t));
        let mut wrote = match before {
            Some(text) => {
                let its = Wrote::of(text);
                let after = last.map(|l| l.text.trim()).unwrap_or_default();
                Wrote {
                    rest: format!("{}\n\n{after}", its.rest).trim().to_owned(),
                    line: None,
                    ..its
                }
            }
            None => whole,
        };
        if last.is_none() && wrote.rest.is_empty() {
            wrote.rest = peek.last_text.clone().unwrap_or_default();
        }
        wrote
    }

    pub fn of(text: &str) -> Wrote {
        let asks = question_of(text);
        let Some(asked) = asks.as_deref() else {
            return Wrote {
                rest: text.trim().to_owned(),
                ..Wrote::default()
            };
        };
        let lines: Vec<&str> = text.lines().collect();
        let has = |l: &&str| l.contains(asked);
        let at = lines.iter().rposition(has);
        let (Some(at), true) = (at, all_asks(text).len() == 1) else {
            // Several questions: none of them is the one, so all of it stays.
            return Wrote {
                asks,
                rest: text.trim().to_owned(),
                ..Wrote::default()
            };
        };
        let says = bare(asked);
        // What stands behind it in its line may be about the list, or say how to choose.
        let ends = bare(lines[at]).ends_with(says);
        let chooses = ends
            && CHOOSES.is_match(says)
            && !YES_OR_NO.is_match(says)
            && !NO_CHOICE.is_match(says)
            && !several(says);
        let (choices, its) = match chooses {
            true => listed(&lines, at, OF_THEM.is_match(says)),
            false => (Vec::new(), at..at),
        };
        let alone = bare(lines[at]) == bare(asked);
        let kept = (0..lines.len()).filter(|i| !its.contains(i) && !(alone && *i == at));
        let rest: Vec<&str> = kept.map(|i| lines[i]).collect();
        let line = lines[at].trim();
        Wrote {
            line: said_once(text, line).then(|| line.to_owned()),
            asks,
            choices,
            rest: rest.join("\n").trim().to_owned(),
        }
    }
}

/// `line` without what only marks it.
fn bare(line: &str) -> &str {
    let line = line.trim();
    let line = item(line).unwrap_or(line);
    line.trim_matches(|c: char| matches!(c, '#' | '*' | '_' | ' '))
}

/// The list right after the line `at`, else (`before`) right before it: what it says, and its lines.
fn listed(lines: &[&str], at: usize, before: bool) -> (Vec<String>, std::ops::Range<usize>) {
    let none = (Vec::new(), at..at);
    let blank = |i: &usize| lines[*i].trim().is_empty();
    let after = (at + 1..lines.len()).find(|i| !blank(i));
    let after = after.filter(|i| item(lines[*i]).is_some());
    let first = after.or_else(|| {
        if !before {
            return None;
        }
        // Back over the list that ends right before it.
        let last = (0..at).rev().find(|i| !blank(i))?;
        let of_list = |i: &usize| item(lines[*i]).is_some() || lines[*i].starts_with([' ', '\t']);
        let first = (0..=last).rev().take_while(|i| of_list(i) || blank(i));
        first.filter(|i| item(lines[*i]).is_some()).last()
    });
    let Some(first) = first else { return none };
    let end = if first > at { lines.len() } else { at };
    let (mut all, mut i): (Vec<String>, usize) = (Vec::new(), first);
    let mut to = first;
    while i < end {
        match item(lines[i]) {
            // What is further in belongs to the item above it, which is no short answer then.
            Some(_) if lines[i].starts_with([' ', '\t']) && !all.is_empty() => return none,
            Some(says) => all.push(says.to_owned()),
            None if lines[i].trim().is_empty() => {
                i += 1;
                continue;
            }
            // Goes on with the item above it, right below that, and not after an empty line: that is more
            // than a short answer.
            None if lines[i].starts_with([' ', '\t']) => {
                if to != i {
                    return none;
                }
                let last = all.last_mut().expect("the first line is an item");
                *last = format!("{last} {}", lines[i].trim());
            }
            // Right below it may still be the same item.
            None if to == i => return none,
            None => break,
        }
        i += 1;
        to = i;
    }
    // Another list may have more of them, or be the one that is meant.
    let has = |all: &[&str]| all.iter().any(|l| item(l).is_some());
    let said = |i: &usize| !blank(i);
    let other = match first > at {
        true => {
            let right_before = (0..at)
                .rev()
                .find(said)
                .is_some_and(|i| item(lines[i]).is_some());
            let counts = |l: &str| {
                item(l).is_some() && l.trim_start().starts_with(|c: char| c.is_ascii_digit())
            };
            // Numbers below the question are its choices, whatever marks stood above.
            let alike = (lines[..at].iter())
                .any(|l| item(l).is_some() && counts(l) == counts(lines[first]));
            has(&lines[to..]) || right_before || (before && alike)
        }
        false => {
            let over = (0..first).rev().find(said);
            has(&lines[..first])
                || over.is_some_and(|i| {
                    let leads = i + 1 == first || lines[i].trim_end().ends_with(':');
                    leads && IS_DONE.is_match(lines[i])
                })
        }
    };
    if other {
        return none;
    }
    let short = |c: &String| c.chars().count() <= LONG && sayable(c);
    let apart = all.iter().collect::<std::collections::HashSet<_>>().len() == all.len();
    match (2..=MOST).contains(&all.len()) && all.iter().all(short) && apart {
        true => (all, first..to),
        false => none,
    }
}

/// `text` as it reads, without the marks of Markdown: a link by its name.
pub fn reads(text: &str) -> String {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]\n]{1,300})\]\([^)\n]*\)").expect("it is tested"));
    let text = LINK.replace_all(text, "$1");
    let text = text.replace("**", "").replace('`', "");
    text.trim().trim_start_matches('#').trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> Wrote {
        Wrote::of(text)
    }

    fn peek(last: Option<&str>, asks: Option<&str>, last_text: Option<&str>) -> Peek {
        Peek {
            last: last.map(|t| pooltime_plugin::LastMessage {
                id: "m1".into(),
                text: t.into(),
                ..Default::default()
            }),
            asks: asks.map(|t| pooltime_plugin::AskingMessage {
                text: t.into(),
                at: None,
            }),
            last_text: last_text.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn a_peek_is_read_by_its_last_message() {
        let w = Wrote::of_peek(&peek(
            Some("All drawn.\n\nWhich do you want?\n\n- red\n- blue"),
            None,
            None,
        ));
        assert_eq!(w.line.as_deref(), Some("Which do you want?"));
        assert_eq!(w.choices, ["red", "blue"]);
        assert_eq!(w.rest, "All drawn.");
    }

    #[test]
    fn what_it_said_after_asking_goes_with_the_question_and_no_line_is_quoted() {
        let asked = "Two are drawn.\n\nShall I build the first?";
        let w = Wrote::of_peek(&peek(Some("Meanwhile the tests pass."), Some(asked), None));
        assert_eq!(w.asks.as_deref(), Some("Shall I build the first?"));
        assert_eq!(
            w.line, None,
            "an answer can't quote a message that isn't the last"
        );
        assert_eq!(w.rest, "Two are drawn.\n\nMeanwhile the tests pass.");
    }

    #[test]
    fn without_a_last_message_its_latest_text_is_what_there_is() {
        let w = Wrote::of_peek(&peek(None, None, Some("The start of a long one.")));
        assert_eq!(
            (w.asks, w.rest.as_str()),
            (None, "The start of a long one.")
        );
    }

    #[test]
    fn a_list_right_after_a_question_that_chooses_is_its_choices() {
        let w = of(
            "All three are done.\n\nWhich of them goes on the start page?\n\n1. The **red** one\n\
             2. The green one,\n   as last year\n3) The photo\n\nEach is 1200 wide.",
        );
        assert_eq!(
            w.asks.as_deref(),
            Some("Which of them goes on the start page?")
        );
        assert_eq!(w.line, w.asks);
        assert_eq!(
            w.choices,
            [
                "The **red** one",
                "The green one, as last year",
                "The photo"
            ]
        );
        assert_eq!(w.rest, "All three are done.\n\n\n\nEach is 1200 wide.");
    }

    #[test]
    fn a_list_right_before_it_is_too() {
        let w = of("Done.\n\n- A: one column\n- B: two columns\n\nWhich do you want?");
        assert_eq!(w.choices, ["A: one column", "B: two columns"]);
        assert_eq!(w.rest, "Done.");
    }

    #[test]
    fn a_question_that_chooses_is_known_by_how_it_begins() {
        for asks in [
            "Which one do you want?",
            "**Which layout should the cart have?**",
            "So, which of them goes first?",
            "For the start page, which banner should I take?",
            "What would you prefer?",
            "Which class should it have?",
            "Which one goes live?",
            "Which is better?",
        ] {
            let w = of(&format!("All are drawn.\n\n{asks}\n\n- red\n- blue"));
            assert_eq!(w.choices, ["red", "blue"], "{asks}");
        }
        for asks in [
            "Which do you want?",
            "Which one would you prefer?",
            "Which of these goes first?",
            "Which of the two do you like best?",
        ] {
            let w = of(&format!("Both are drawn:\n\n- red\n- blue\n\n{asks}"));
            assert_eq!(w.choices, ["red", "blue"], "{asks}");
        }
    }

    /// In doubt the list stays in the text, and the owner answers in their own words.
    #[test]
    fn what_is_no_list_of_answers_stays_as_it_is() {
        for text in [
            // It wants a yes.
            "Shall I do these?\n\n- the cart\n- the mail",
            // It wants words.
            "What do you think of it?\n\n- the cart\n- the mail",
            "How should it go on?\n\n- the cart\n- the mail",
            // What it did, and a question about something else.
            "I changed:\n\n- the cart\n- the mail\n\nWhich release should it be in?",
            // Something else stands between.
            "Which one do you want?\n\nI looked at all of them.\n\n- the cart\n- the mail",
            // One is no choice.
            "Which one do you want?\n\n- the cart",
            "Which one do you want?\n\n- the cart\n- the cart",
            // Lists in lists.
            "Which one do you want?\n\n- the cart\n  - with mail\n- the mail",
            // A yes or no again, with a word in it that chooses elsewhere.
            "Shall I remove these options?\n\n- dark mode\n- beta sign-in",
            "Shall I merge the fixes, which are all green?\n\n- the cart\n- the mail",
            "Should I pick these up next?\n\n- the cart\n- the mail",
            "Do you prefer that I do these today?\n\n- the cart\n- the mail",
            "Is it clear which one is which?\n\n- the cart\n- the mail",
            // What is done already, or is said to be something else.
            "I changed:\n\n- the cart\n- the mail\n\nWhich should I do next?",
            "I changed:\n\n- the cart\n- the mail\n\nWhich one do you want next?",
            "Which release should it go in? These are done:\n\n- the cart\n- the mail",
            "Which one do you want? (pick two)\n\n- the cart\n- the mail",
            "Which brings me to my question: shall I merge these?\n\n- the cart\n- the mail",
            "Which is why I ask: may I delete both?\n\n- the cart\n- the mail",
            "Which means I need your OK?\n\n- the cart\n- the mail",
            "Which one is right, or should I do both?\n\n- the cart\n- the mail",
            // It wants several.
            "Which two do you want?\n\n- red\n- blue\n- green",
            "Which ones do you want?\n\n- red\n- blue",
            "Which banners should I take?\n\n- red\n- blue",
            "I deleted these:\n\n- the cart\n- the mail\n\nWhich do you want?",
            // The list above is meant.
            "Both are drawn:\n\n- red\n- blue\n\nWhich do you want?\n\n- The tests are green\n- It is live",
            "Both are drawn:\n\n- red\n- blue\n\nLook at them.\n\nWhich do you want?\n\n- The tests are green\n- It is live",
            // A list with more to it than its first lines.
            "Which one do you want?\n\n1. Red\n2. Green\n\n   as last year\n3. Photo",
            "Which one do you want?\n\n- Red\n- Green, which\nis calm\n- Photo",
            "Which one do you want?\n\n- Red\n- Green\n\nOr one of the new ones:\n\n- Photo\n- Film",
            "The old ones:\n\n- Red\n- Green\n\nThe new ones:\n\n- Photo\n- Film\n\nWhich do you want?",
            // What Claude Code would read more in.
            "Which one do you want?\n\n- see @README.md\n- the mail",
        ] {
            let w = of(text);
            assert_eq!(w.choices, [""; 0], "{text}");
            assert!(w.rest.contains("- ") || w.rest.contains("2. Green"), "{text}");
        }
        let many: String = (0..10).map(|n| format!("\n- way {n}")).collect();
        assert!(of(&format!("Which one do you want?\n{many}"))
            .choices
            .is_empty());
    }

    #[test]
    fn with_several_questions_nothing_is_taken_out() {
        let text =
            "Which colour do you want?\n\n- red\n- blue\n\nAnd should I tell you when it is live?";
        let w = of(text);
        assert!(w.choices.is_empty() && w.line.is_none());
        assert_eq!(w.rest, text);
        assert!(w.asks.is_some());
    }

    #[test]
    fn a_message_that_asks_nothing_is_all_there_is() {
        let text = "The pictures are final. I told the assistant.";
        assert_eq!(
            of(text),
            Wrote {
                rest: text.into(),
                ..Wrote::default()
            }
        );
    }

    /// Before the question on its own line more may stand: that line is what an answer quotes.
    #[test]
    fn a_question_in_the_middle_of_a_line_keeps_it() {
        let w = of("It is built. Do you want it in the next release? It is small.");
        assert_eq!(
            w.asks.as_deref(),
            Some("Do you want it in the next release?")
        );
        assert!(w.rest.contains("It is built."));
        assert!(w.line.unwrap().ends_with("It is small."));
        // One that can't be quoted has none.
        assert_eq!(of("Do you want \u{201c}red\u{201d}?").line, None);
    }

    #[test]
    fn a_choice_reads_without_its_marks() {
        assert_eq!(
            reads("**The red one**: `new` [as drawn](/w/red.png)"),
            "The red one: new as drawn"
        );
    }
}
