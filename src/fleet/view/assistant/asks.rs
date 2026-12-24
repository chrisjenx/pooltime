//! What sending a ticked answer does, said before it goes: by the words of the answer and of what it
//! answers, never by the judge's. An act is named as done ("merges #12") only for a plain yes to a
//! question that asks to do it or an answer that says only that; anything else that names one says
//! "mentions a merge".

use super::one_line;
use crate::fleet::guess::{self, act, words_at, CANT_UNDO};
use crate::fleet::server::assistant::act::first_word;
use crate::fleet::server::assistant::rules::KEYWORD_SCREEN;
use crate::fleet::view::model::truncate;

/// One thing sending an answer does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Act {
    pub text: String,
    /// It does it for sure; else it only comes up ("mentions a merge").
    pub sure: bool,
    /// It can't be undone. A merge and a sign-off are said as they are.
    pub lasts: bool,
}

/// What sending the ticked answers does, said under them and on the held row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Asks {
    /// It can't be undone, by the judge's word: nothing it does is named.
    pub for_good: bool,
    /// What it does, in the order it is said: what can't be undone last.
    pub acts: Vec<Act>,
}

/// The least of a name that still tells it, and the most of one that is said.
pub(super) const NAME_MIN: usize = 8;
pub(super) const NAME_MOST: usize = 40;

impl Asks {
    /// What it does, a piece each, with whether it is amber: sure, or never to be undone. Names in
    /// quotes have `max` characters at most.
    pub(super) fn pieces(&self, max: usize) -> Vec<(String, bool)> {
        const LASTS: &str = "can't be undone";
        if self.for_good && self.acts.is_empty() {
            return vec![(LASTS.to_owned(), true)];
        }
        // The warning covers all that follows it.
        let first = self.acts.iter().position(|a| a.lasts);
        let piece = |(n, a): (usize, &Act)| {
            let text = name_cut(&a.text, max);
            let text = match first == Some(n) {
                true => format!("{LASTS}: {text}"),
                false => text,
            };
            (text, a.sure || a.lasts)
        };
        self.acts.iter().enumerate().map(piece).collect()
    }

    /// The same where there is room for one: the weightiest, and how many more there are.
    pub(super) fn weightiest(&self, max: usize) -> Vec<(String, bool)> {
        let at = self.acts.iter().position(|a| a.lasts).unwrap_or(0);
        let mut one = Asks {
            acts: self.acts.get(at).cloned().into_iter().collect(),
            ..self.clone()
        }
        .pieces(max);
        if let (Some((text, _)), true) = (one.first_mut(), self.acts.len() > 1) {
            text.push_str(&format!(" +{}", self.acts.len() - 1));
        }
        one
    }
}

/// `act` with the name it quotes in at most `max` characters.
fn name_cut(act: &str, max: usize) -> String {
    match (act.find('"'), act.rfind('"')) {
        (Some(from), Some(to)) if from < to => {
            let name = truncate(&act[from + 1..to], max);
            format!("{}{name}{}", &act[..=from], &act[to..])
        }
        _ => act.to_owned(),
    }
}

/// An answer, what the question is called, and what it answers in every wording there is.
pub(super) struct Unit<'a> {
    pub label: &'a str,
    pub asked: Vec<&'a str>,
    pub reply: &'a str,
}

/// Whether `reply` plainly leaves things as they are: "Keep them", "Hold", "Leave it". Not a bare
/// "No", which may let something happen ("Any objection?").
fn leaves(reply: &str) -> bool {
    guess::declines(reply) && first_word(reply, &["no"]).is_none()
}

/// What sending `units` does or names, in code's words: none for an answer that leaves things as
/// they are. A word of the keyword screen that can be taken back is said only where nothing else is.
pub(super) fn named(units: &[Unit]) -> Vec<Act> {
    let mut found: Vec<(&'static str, Act)> = Vec::new();
    for u in units.iter().filter(|u| !leaves(u.reply)) {
        for word in [u.reply]
            .iter()
            .chain(&u.asked)
            .flat_map(|t| acts(t))
            .collect::<Vec<_>>()
        {
            // A plain no to a question that asks for it: there is nothing to say.
            if guess::declines(u.reply)
                && does(
                    &Unit {
                        reply: "Yes",
                        asked: u.asked.clone(),
                        ..*u
                    },
                    word,
                )
            {
                continue;
            }
            let sure = does(u, word);
            let text = if sure {
                said(u, word)
            } else {
                format!("mentions {}", mention(word))
            };
            if !found.iter().any(|(_, a)| a.text == text) {
                let lasts = sure && lasting(word) && !["merge", SIGNS].contains(&word);
                found.push((word, Act { text, sure, lasts }));
            }
        }
    }
    if found.iter().any(|(w, _)| lasting(w)) {
        found.retain(|(w, _)| lasting(w));
    }
    found.sort_by_key(|(_, a)| (a.lasts, !a.sure));
    found.into_iter().map(|(_, a)| a).collect()
}

/// What sending the answers `units` does, when that is worth a word: it can't be undone (`for_good`,
/// the judge's), or it or what is asked names an act, a sign-off or a word of the keyword screen.
/// `around`: every other wording of what is asked. `held_for`: the word a judge held it for.
pub(super) fn asks(
    units: &[Unit],
    around: Vec<&str>,
    held_for: Option<&str>,
    for_good: bool,
) -> Option<Asks> {
    if units.iter().all(|u| leaves(u.reply)) {
        return None;
    }
    let does = units.iter().filter(|u| !leaves(u.reply));
    let texts = does.flat_map(|u| u.asked.iter().chain([&u.reply]));
    let word = (texts.chain(&around).copied())
        .chain(held_for)
        .find_map(guess::hit);
    let mut acts = named(units);
    if acts.is_empty() {
        acts = named(&[Unit {
            label: "",
            asked: around,
            reply: "",
        }]);
    }
    if let Some(w) = word.filter(|_| acts.is_empty()) {
        acts.push(Act {
            text: format!("mentions {}", mention(w)),
            sure: false,
            lasts: false,
        });
    }
    let for_good = for_good && acts.is_empty();
    (for_good || !acts.is_empty()).then_some(Asks { for_good, acts })
}

/// How `word` is named where it only comes up.
fn mention(word: &str) -> &'static str {
    match word {
        "email" | "message" | "slack" | "tweet" | "post" => "a message",
        "invoice" | "price" => "money",
        "delete" => "a delete",
        _ => act(word).noun,
    }
}

/// The pseudo-word of a sign-off, as [`guess::hit`] gives it.
const SIGNS: &str = "sign off";

fn lasting(word: &str) -> bool {
    word == SIGNS || !KEYWORD_SCREEN.contains(&word) || CANT_UNDO.contains(&word)
}

/// Every act `text` names, by its word: those that can't be taken back, a sign-off, and those of
/// the keyword screen.
fn acts(text: &str) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = guess::all_acts(text);
    if guess::signs_off(text) {
        out.push(SIGNS);
    }
    let soft = KEYWORD_SCREEN.iter().filter(|w| !CANT_UNDO.contains(w));
    out.extend(soft.filter(|w| first_word(text, &[**w]).is_some()));
    out
}

/// `text` from its word `n` on, when that is `word` as one tells someone to do it: what follows it.
fn after_verb<'a>(text: &'a str, n: usize, word: &'static str) -> Option<&'a str> {
    let text = &text[words_at(text).get(n)?.0.start..];
    guess::verbs(word).into_iter().find_map(|v| {
        let rest = text.get(v.len()..)?;
        let ends = !rest.starts_with(char::is_alphanumeric);
        (ends && text[..v.len()].eq_ignore_ascii_case(v)).then_some(rest)
    })
}

/// What comes after the verb in an answer that opens with `word` and says no more than to do it:
/// "Merge it", "Yes, merge #12", "Squash and merge", but not "Merge later".
fn told<'a>(reply: &'a str, word: &'static str) -> Option<&'a str> {
    let words = words_at(reply);
    let at = |n: usize| words.get(n).map_or("", |(_, w)| w.as_str());
    let mut n = usize::from(matches!(at(0), "yes" | "yep" | "yeah" | "ok" | "okay"));
    if (at(n), at(n + 1)) == ("squash", "and") {
        n += 2;
    }
    let rest = after_verb(reply, n, word)?;
    let things = guess::things(word);
    let filler = |w: &str| w == "them" || w == "pr" || things.contains(&w);
    let more: Vec<&str> = rest
        .split_whitespace()
        .filter(|w| {
            let bare = w.trim_matches(|c: char| !c.is_alphanumeric() && c != '#');
            let number = bare
                .strip_prefix('#')
                .is_some_and(|n| n.parse::<u64>().is_ok());
            !number && !filler(&bare.to_lowercase())
        })
        .collect();
    guess::bare_yes(&format!("do {}", more.join(" "))).then_some(rest)
}

/// Whether the answer does `word` for sure: it opens with the verb, or says a plain yes to a
/// question that asks to do it.
fn does(u: &Unit, word: &'static str) -> bool {
    let asks_to = |s: &&str| {
        let words = words_at(s);
        let at = |n: usize| words[n].1.as_str();
        let clear = !(0..words.len()).any(|n| matches!(at(n), "or" | "not" | "don't"));
        let told = |n: usize| {
            let may = |w: &str| matches!(w, "shall" | "should" | "can" | "may" | "could" | "do");
            let before = match n.checked_sub(1).map(at) {
                None => true,
                Some("to") => n > 1 && matches!(at(n - 2), "me" | "ok" | "okay" | "ready"),
                Some("i" | "we") => n > 1 && may(at(n - 2)),
                Some(_) => false,
            };
            before && after_verb(s, n, word).is_some()
        };
        clear && (word == SIGNS || (0..words.len()).any(told)) && acts(s).contains(&word)
    };
    told(u.reply, word).is_some() || (guess::bare_yes(u.reply) && u.asked.iter().any(asks_to))
}

/// Whether `word` is done to a pull request, or to nothing that is named.
fn by_number(word: &str) -> bool {
    matches!(word, "merge" | "release" | "deploy")
}

/// What the answer does, and to what: a pull request by its number, else what the question is
/// called.
fn said(u: &Unit, word: &'static str) -> String {
    let does = act(word).does;
    if by_number(word) {
        // The question's, where the answer has none.
        let own = numbers([u.reply]);
        let all = if own.is_empty() {
            numbers(u.asked.iter().copied())
        } else {
            own
        };
        return match all[..] {
            [n] => format!("{does} #{n}"),
            _ => does.to_owned(),
        };
    }
    let label = one_line(u.label);
    if label.is_empty() {
        return does.to_owned();
    }
    let label = format!("\"{label}\"");
    if word == SIGNS {
        return format!("signs off {label}");
    }
    let thing = [" data", " something", " it"]
        .into_iter()
        .find(|t| does.contains(t));
    match thing {
        Some(t) => does.replacen(t, &format!(" {label}"), 1),
        None if !does.contains(' ') => format!("{does} {label}"),
        None => does.to_owned(),
    }
}

/// The pull requests in `texts`, each once.
fn numbers<'a>(texts: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for t in texts {
        for part in t.split('#').skip(1) {
            let end = part.find(|c: char| !c.is_ascii_digit());
            let n = &part[..end.unwrap_or(part.len())];
            if !n.is_empty() && !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(label: &str, asked: &[&str], reply: &str) -> String {
        let unit = Unit {
            label,
            asked: asked.to_vec(),
            reply,
        };
        let a = Asks {
            for_good: false,
            acts: named(&[unit]),
        };
        let all: Vec<String> = a.pieces(NAME_MOST).into_iter().map(|(t, _)| t).collect();
        all.join(" · ")
    }

    #[test]
    fn an_answer_says_what_it_does_only_when_it_does_it_for_sure() {
        for (asked, reply, want) in [
            // It opens with the verb, or is a plain yes to a question about it.
            (
                &["Merge #12", "Merge it now?"][..],
                "Yes, merge it",
                "merges #12",
            ),
            (&["Merge #12?"], "Yes", "merges #12"),
            (&["Merge #12?"], "Go ahead", "merges #12"),
            (&["Shall I merge #12?"], "Yes please", "merges #12"),
            (&["Is #12 OK to merge?"], "OK", "merges #12"),
            (&["Merge #12?"], "Squash and merge", "merges #12"),
            (&["What now?"], "Merge it", "merges"),
            (&["Merge #12?"], "Merge the other one", "mentions a merge"),
            (&["Merge #12?"], "Merge PR #12 now", "merges #12"),
            (&["Can I merge #12?"], "Yes", "merges #12"),
            (
                &["What now?"],
                "Delete them",
                "can't be undone: deletes data",
            ),
            // The verb with more after it may be anything.
            (&["Merge #12?"], "Merge later", "mentions a merge"),
            (&["Merge #12?"], "Merge conflict first", "mentions a merge"),
            (&["What now?"], "Delete nothing", "mentions a delete"),
            (&["What now?"], "Release notes first", "mentions a release"),
            // "I merge" in a question that asks something else.
            (
                &["Do you want to review before I merge #12?"],
                "Yes",
                "mentions a merge",
            ),
            (
                &["Do you want to review before I merge #12?"],
                "No",
                "mentions a merge",
            ),
            (&["Any objection to merging #12?"], "No", "mentions a merge"),
            // "To merge" in a question about waiting, or about who does it.
            (&["Can I wait to merge #12?"], "Yes", "mentions a merge"),
            (
                &["Is it too early to merge #12?"],
                "Yes",
                "mentions a merge",
            ),
            (
                &["Do you need to merge #12 first?"],
                "Yes",
                "mentions a merge",
            ),
            (
                &["Would you like to delete the old photos yourself?"],
                "Yes",
                "mentions a delete",
            ),
            (&["Want me to merge #12?"], "Yes", "merges #12"),
            // A plain no to a question about it leaves nothing to say.
            (&["Merge #12?"], "No", ""),
            (&["Merge #12?"], "Merge #13", "merges #13"),
            (&["Merge #12 and #13?"], "Yes", "merges"),
            (
                &["The branch"],
                "Push it to main",
                "can't be undone: pushes to main",
            ),
            (&["Shall I tag it?"], "Yes, go ahead", "tags a release"),
            // Anything else that names one only mentions it.
            (&["Merge #12?"], "No, hold it", ""),
            (
                &["Merge #12?"],
                "Not yet, merge it later",
                "mentions a merge",
            ),
            (&["Merge #12?"], "Don't merge it", "mentions a merge"),
            (
                &["Merge #12?"],
                "Yes, but show me first",
                "mentions a merge",
            ),
            (&["Merge #12?"], "The small one", "mentions a merge"),
            (&["Shall I hold the merge?"], "Yes", "mentions a merge"),
            (&["Merge it or close it?"], "Yes", "mentions a merge"),
            (&["OK to not merge it?"], "Yes", "mentions a merge"),
            (&["Is the release done?"], "Yes", "mentions a release"),
            (&["What now?"], "Fix the merge conflict", "mentions a merge"),
            (&["Delete it?"], "No, keep it", ""),
            (&["The bill"], "I'll refund it", "mentions a refund"),
            (
                &["What next?"],
                "Merge it and delete the branch",
                "mentions a merge · mentions a delete",
            ),
            (&["Which colour?"], "Red", ""),
        ] {
            assert_eq!(says("", asked, reply), want, "{asked:?} {reply}");
        }
    }

    #[test]
    fn an_act_says_what_it_is_done_to_by_the_questions_label() {
        for (label, ask, reply, want) in [
            (
                "Old photos",
                "Delete them for good?",
                "Yes, delete them",
                "can't be undone: deletes \"Old photos\"",
            ),
            (
                "Delete old photos",
                "Delete them for good?",
                "Yes",
                "can't be undone: deletes \"Delete old photos\"",
            ),
            (
                "",
                "Delete them for good?",
                "Yes",
                "can't be undone: deletes data",
            ),
            (
                "Test data",
                "Wipe it?",
                "Yes, wipe it",
                "can't be undone: wipes \"Test data\"",
            ),
            (
                "Map drawing",
                "Is the drawing signed off?",
                "Yes, signed off",
                "signs off \"Map drawing\"",
            ),
            (
                "Map drawing",
                "Do you sign off the drawing?",
                "Yes",
                "signs off \"Map drawing\"",
            ),
            (
                "Region",
                "Go live in the north?",
                "Go live",
                "can't be undone: goes live",
            ),
            ("Old photos", "Delete them?", "No, keep them", ""),
        ] {
            assert_eq!(says(label, &[label, ask], reply), want, "{label} {reply}");
        }
    }
}
