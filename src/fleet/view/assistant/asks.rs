//! What sending a ticked answer does, said before it goes: by the words of the answer and of what it
//! answers, never by the judge's. An act is named as done ("merges #12") only for a plain yes to a
//! question that asks to do it or an answer that says only that; anything else that names one says
//! "mentions a merge". A decision that is marked with a risk says that too, whatever the answer is:
//! nothing here ever says that something does not happen.

use unicode_width::UnicodeWidthStr;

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
    /// What the decision is marked with ("deletes data"), where no act that is named is that one:
    /// true whatever the answer is.
    pub marks: Vec<String>,
    /// What it does, in the order it is said: what can't be undone last.
    pub acts: Vec<Act>,
}

const LASTS: &str = "can't be undone";

/// The least of a name that still tells it, and the most of one that is said.
pub(super) const NAME_MIN: usize = 8;
pub(super) const NAME_MOST: usize = 40;

impl Asks {
    /// What it does, a piece each, with whether it is amber: sure, or never to be undone. Names in
    /// quotes have `max` characters at most. `short`: the mark in its short form.
    pub(super) fn pieces(&self, max: usize, short: bool) -> Vec<(String, bool)> {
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
        let mut out: Vec<(String, bool)> = self.acts.iter().enumerate().map(piece).collect();
        if let Some(mark) = self.mark(short) {
            out.insert(first.unwrap_or(out.len()), (mark, true));
        }
        out
    }

    /// What the decision is marked with, as it is said.
    fn mark(&self, short: bool) -> Option<String> {
        let first = self.marks.first()?;
        Some(match short {
            true => format!("{first}?"),
            false if self.acts.is_empty() => {
                format!("this decision is marked \"{}\"", self.marks.join(", "))
            }
            false => format!("marked \"{}\"", self.marks.join(", ")),
        })
    }

    /// The same where there is room for one act: the weightiest, how many more there are, and the
    /// mark. `warns`: with that it can't be undone.
    pub(super) fn weightiest(&self, max: usize, warns: bool) -> Vec<(String, bool)> {
        let at = self.acts.iter().position(|a| a.lasts).unwrap_or(0);
        let mut act = self.acts.get(at).cloned();
        if let Some(a) = act.as_mut().filter(|_| !warns) {
            a.lasts = false;
        }
        let mut one = Asks {
            marks: self.marks.clone(),
            acts: act.into_iter().collect(),
        }
        .pieces(max, true);
        if let (Some((text, _)), true) = (one.last_mut(), self.acts.len() > 1) {
            text.push_str(&format!(" +{}", self.acts.len() - 1));
        }
        one
    }

    /// The same in a footer.
    pub(super) fn briefly(&self, max: usize) -> Option<String> {
        let sure = || self.acts.iter().find(|a| a.sure);
        let act = self.acts.iter().find(|a| a.lasts).or_else(sure);
        let act = act.map(|a| name_cut(&a.text, max));
        let all: Vec<String> = act.into_iter().chain(self.mark(true)).collect();
        (!all.is_empty()).then(|| all.join(", "))
    }
}

/// `text` in at most `max` columns of the screen.
pub(super) fn cut_cols(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_owned();
    }
    let cut = (0..=max).rev().map(|n| truncate(text, n));
    cut.into_iter()
        .find(|t| t.width() <= max)
        .unwrap_or_default()
}

/// `act` with the name it quotes in at most `max` columns.
pub(super) fn name_cut(act: &str, max: usize) -> String {
    match (act.find('"'), act.rfind('"')) {
        (Some(from), Some(to)) if from < to => {
            let name = cut_cols(&act[from + 1..to], max);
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
    /// The session's pull requests, and whether each is open.
    pub prs: &'a [(u64, bool)],
}

/// What sending `units` does or names, in code's words, each with its word. A word that can be taken
/// back and only comes up is said only where nothing else is.
fn named(units: &[Unit]) -> Vec<(&'static str, Act)> {
    let mut found: Vec<(&'static str, Act)> = Vec::new();
    for u in units {
        let asked = u.asked.iter().flat_map(|t| acts(t));
        for word in acts(u.reply).into_iter().chain(asked).collect::<Vec<_>>() {
            let sure = does(u, word);
            let text = if sure {
                said(u, word)
            } else if word == PUSHES {
                // As often a thing that is talked of: "push notifications".
                continue;
            } else {
                format!("mentions {}", mention(word))
            };
            if !found.iter().any(|(_, a)| a.text == text) {
                let lasts = sure && lasting(word) && !["merge", SIGNS].contains(&word);
                found.push((word, Act { text, sure, lasts }));
            }
        }
    }
    let weighs = |w: &str, a: &Act| lasting(w) || a.sure || w == "drop";
    if found.iter().any(|(w, a)| weighs(w, a)) {
        found.retain(|(w, a)| weighs(w, a));
    }
    found.sort_by_key(|(_, a)| (a.lasts, !a.sure));
    found
}

/// What sending the answers `units` does, when that is worth a word: it, or what is asked, names an
/// act, a sign-off or a word of the keyword screen, or the decision is marked. `around`: every other
/// wording of what is asked. `held_for`: the word a judge held it for. `mark`: the risk the judge
/// marked the decision with ("deletes data"), said unless the answer names that same act.
/// `for_good`: the judge says that it can't be undone, which is a mark too where no act is named.
pub(super) fn asks(
    units: &[Unit],
    around: Vec<&str>,
    held_for: Option<&str>,
    for_good: bool,
    mark: Option<&str>,
) -> Option<Asks> {
    if units.is_empty() {
        return None;
    }
    let texts = (units.iter()).flat_map(|u| u.asked.iter().chain([&u.reply]));
    let word = (texts.chain(&around).copied())
        .chain(held_for)
        .find_map(guess::hit);
    let mut acts = named(units);
    if acts.is_empty() {
        acts = named(&[Unit {
            label: "",
            asked: around,
            reply: "",
            prs: &[],
        }]);
    }
    if let Some(w) = word.filter(|_| acts.is_empty()) {
        let text = format!("mentions {}", mention(w));
        let (sure, lasts) = (false, false);
        acts.push((w, Act { text, sure, lasts }));
    }
    let mark = mark.filter(|m| !acts.iter().any(|(w, a)| a.sure && is_same(w, m)));
    if let Some(mark) = mark {
        // That it only comes up is said by the mark.
        acts.retain(|(w, _)| !is_same(w, mark));
    }
    let for_good = for_good && acts.is_empty();
    let marks = mark.into_iter().chain(for_good.then_some(LASTS));
    let marks: Vec<String> = marks.map(str::to_owned).collect();
    let acts: Vec<Act> = acts.into_iter().map(|(_, a)| a).collect();
    (!marks.is_empty() || !acts.is_empty()).then_some(Asks { marks, acts })
}

/// Whether doing `word` is the very act that `mark` names.
fn is_same(word: &str, mark: &str) -> bool {
    match mark {
        "deletes data" => {
            let word = word.split(' ').next().unwrap_or(word);
            let all = ["delete", "purge", "wipe", "erase", "destroy", "rm", "drop"];
            all.contains(&word) || [TRUNCATES, "clear"].contains(&word)
        }
        "spends money" => does_it(word) == mark || matches!(word, "refund" | "subscribe"),
        "goes public" => word == "publish" || [mark, "goes live"].contains(&does_it(word)),
        "contacts someone" => ["sends a message", "goes to a client"].contains(&does_it(word)),
        "risky deploy" => word == "deploy",
        "secrets" => does_it(word) == "uses a secret",
        _ => false,
    }
}

/// How `word` is named where it only comes up.
fn mention(word: &str) -> &'static str {
    match word {
        TRUNCATES => "a truncate",
        CLEARS => "clearing it out",
        WRITES | SENDS => "a message",
        "email" | "message" | "slack" | "tweet" | "post" => "a message",
        "invoice" | "price" => "money",
        "delete" => "a delete",
        _ => act(word).noun,
    }
}

/// The pseudo-word of a sign-off, as [`guess::hit`] gives it.
const SIGNS: &str = "sign off";

const TRUNCATES: &str = "truncate";
const CLEARS: &str = "clear out";
const WRITES: &str = "write to";
const SENDS: &str = "send to";
const PUSHES: &str = "push";
/// The pseudo-word of a message to one, as [`guess::all_acts`] gives it.
const CLIENT: &str = "send to a client";

/// Acts that are only named here (they bar no suggestion): the verbs, and what one of them is done to
/// where the verb alone may mean anything.
const MORE: &[(&str, &[&str], &[&str])] = &[
    (TRUNCATES, &["truncate"], &[]),
    (CLEARS, &["clear"], &["out"]),
    (
        WRITES,
        &["send", "reply", "respond", "write"],
        &[
            "newsletter",
            "announcement",
            "invite",
            "invites",
            "customer",
            "customers",
            "client",
            "clients",
        ],
    ),
    (
        SENDS,
        &["send"],
        &["people", "everyone", "subscribers", "users"],
    ),
    (PUSHES, &["push"], &[]),
];

/// The words `word` is told with where it is a verb.
fn verbs(word: &'static str) -> Vec<&'static str> {
    match MORE.iter().find(|(w, ..)| *w == word) {
        Some((_, verbs, _)) => verbs.to_vec(),
        None => guess::verbs(word),
    }
}

/// What `word` is done to, as an answer that says no more than to do it may have it.
fn things(word: &str) -> Vec<&'static str> {
    match word {
        TRUNCATES => vec!["table", "tables", "rows", "log", "logs", "data"],
        PUSHES => vec!["branch", "commit", "commits", "changes"],
        _ => match MORE.iter().find(|(w, ..)| *w == word) {
            Some((.., things)) => things.to_vec(),
            None => guess::things(word),
        },
    }
}

/// What doing `word` is.
fn does_it(word: &str) -> &'static str {
    match word {
        TRUNCATES => "truncates it",
        CLEARS => "clears it out",
        WRITES | SENDS => "sends a message",
        PUSHES => "pushes",
        _ => act(word).does,
    }
}

fn lasting(word: &str) -> bool {
    if MORE.iter().any(|(w, ..)| *w == word) {
        return matches!(word, TRUNCATES | CLEARS);
    }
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
    let more = MORE.iter().filter(|(_, verbs, things)| {
        let to = things.is_empty() || first_word(text, things).is_some();
        to && first_word(text, verbs).is_some()
    });
    for (w, ..) in more {
        // Said better already: a push to main, a message to a client.
        let said = match *w {
            PUSHES => out.iter().any(|w| w.contains("push")),
            WRITES | SENDS => (out.iter()).any(|w| mention(w) == "a message" || *w == CLIENT),
            _ => false,
        };
        if !said {
            out.push(w);
        }
    }
    out
}

/// `text` from its word `n` on, when that is `word` as one tells someone to do it: what follows it.
fn after_verb<'a>(text: &'a str, n: usize, word: &'static str) -> Option<&'a str> {
    let text = &text[words_at(text).get(n)?.0.start..];
    verbs(word).into_iter().find_map(|v| {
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
    let things = things(word);
    let more = MORE.iter().any(|(w, ..)| *w == word);
    let small = |w: &str| more && matches!(w, "the" | "to" | "a" | "all");
    let filler = |w: &str| w == "them" || w == "pr" || things.contains(&w) || small(w);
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
    let does = does_it(word);
    if by_number(word) {
        // The question's, where the answer has none.
        let all = match u.reply.contains('#') {
            true => numbers([u.reply], word, u.prs),
            false => numbers(u.asked.iter().copied(), word, u.prs),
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

/// The pull requests in `texts`, each once: a number after `word` or "PR" with no name after it
/// ("the #398 fix"), or that of an open pull request of the session's (`prs`). Any other may be an
/// issue's; one that is merged or closed is not what this is about.
fn numbers<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    word: &'static str,
    prs: &[(u64, bool)],
) -> Vec<u64> {
    let told = verbs(word);
    let mut out: Vec<u64> = Vec::new();
    for t in texts {
        // After the verb, or after "PR", where "the" may be before the number.
        let (mut on, mut pr) = (false, false);
        let tokens: Vec<&str> = t
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | ',' | '(' | ')'))
            .collect();
        for (at, token) in tokens.iter().enumerate() {
            let (lead, number) = token.split_once('#').unwrap_or((token, ""));
            let lead = lead.trim_matches(|c: char| !c.is_alphanumeric());
            let lead = lead.to_lowercase();
            match lead.as_str() {
                // "PRs #12 and #13", "merge the pull request #12".
                "" | "and" | "pull" => {}
                "the" => on = pr,
                "pr" | "prs" | "request" | "requests" => (on, pr) = (true, true),
                w => (on, pr) = (told.contains(&w), false),
            }
            let end = number.find(|c: char| !c.is_ascii_digit());
            let n = number[..end.unwrap_or(number.len())].parse::<u64>().ok();
            // "#398's fix", "#398-fix".
            let more = end.is_some_and(|end| {
                let mut rest = number[end..].chars();
                rest.next().is_some_and(|c| matches!(c, '\'' | '’' | '-'))
                    && rest.next().is_some_and(char::is_alphanumeric)
            });
            if let Some(n) = n.filter(|_| !more) {
                let on = on && (pr || end.is_some() || !names_it(tokens.get(at + 1)));
                let open = prs.iter().find(|(pr, _)| *pr == n).map(|(_, open)| *open);
                if open.unwrap_or(on) && !out.contains(&n) {
                    out.push(n);
                }
            }
            if token.ends_with(['.', '!', '?', ';', ':']) {
                on = false;
            }
        }
    }
    out
}

/// Whether the word after a number may be what it is the number of: "#398 fix". Not one that goes on
/// with the sentence: "#12 now", "#12 into main".
fn names_it(next: Option<&&str>) -> bool {
    const GOES_ON: &[&str] = &[
        "now", "and", "or", "first", "too", "into", "to", "in", "on", "once", "when", "while",
        "today", "tonight", "tomorrow", "before", "after", "if", "then", "with", "without", "for",
        "as", "at", "by", "from", "is", "yet", "please", "next", "right", "anyway",
    ];
    let word = next.map(|w| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    });
    word.is_some_and(|w| {
        let number = w.chars().all(|c| c.is_ascii_digit());
        !number && !GOES_ON.contains(&w.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(label: &str, asked: &[&str], reply: &str) -> String {
        let unit = Unit {
            label,
            asked: asked.to_vec(),
            reply,
            prs: &[(20, true), (21, true), (30, false)],
        };
        let a = Asks {
            marks: Vec::new(),
            acts: named(&[unit]).into_iter().map(|(_, a)| a).collect(),
        };
        let all: Vec<String> = a
            .pieces(NAME_MOST, false)
            .into_iter()
            .map(|(t, _)| t)
            .collect();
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
            // A number that is not told to be a pull request's may be an issue's.
            (&["Is #12 OK to merge?"], "OK", "merges"),
            (&["Is #20 OK to merge?"], "OK", "merges #20"),
            (
                &["The fix for issue #398 is ready. Merge it?"],
                "Merge it",
                "merges",
            ),
            (
                &["#398 is fixed in PR #41. Merge it?"],
                "Merge it",
                "merges #41",
            ),
            (&["PR #30 is in. Merge #20?"], "Merge it", "merges #20"),
            (&["Merge #20 on top of #21?"], "Yes", "merges"),
            (&["Merge the PRs #12, #13?"], "Yes", "merges"),
            (&["Merge #12?"], "Merge it (fixes #398)", "mentions a merge"),
            (&["Merge the #398 fix?"], "Yes", "merges"),
            (&["Merge #398's fix?"], "Yes", "merges"),
            (&["Merge #398 fix?"], "Yes", "merges"),
            (&["Merge the PR #41?"], "Yes", "merges #41"),
            (&["Merge #41 into main?"], "Yes", "merges #41"),
            // An "or" hides nothing.
            (
                &["Delete the old rows and email or call the customers?"],
                "Yes, email them",
                "sends a message · mentions a delete · can't be undone: goes to a client",
            ),
            (
                &["Merge #12 and drop the old table?"],
                "Yes",
                "merges #12 · mentions a drop",
            ),
            (
                &["Send it to all 1,200 people on the list?"],
                "Yes",
                "sends a message",
            ),
            (
                &["Merge #12, or drop the branch?"],
                "Drop the branch",
                "mentions a drop · mentions a merge",
            ),
            (
                &["The table"],
                "Truncate it",
                "can't be undone: truncates it",
            ),
            (
                &["The old rows"],
                "Clear them out",
                "can't be undone: clears it out",
            ),
            (
                &["Long names"],
                "Truncate long names",
                "mentions a truncate",
            ),
            (&["Ready?"], "Send the newsletter", "sends a message"),
            (&["What now?"], "Reply to the customer", "sends a message"),
            (&["The branch"], "Push it", "pushes"),
            (&["Push the branch?"], "Yes", "pushes"),
            (&["Which push sound?"], "The short one", ""),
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
            // Nor does a no say that it does not happen.
            (&["Merge #12?"], "No", "mentions a merge"),
            (&["Merge #12?"], "Merge #13", "merges #13"),
            (&["Merge #12 and #13?"], "Yes", "merges"),
            (
                &["The branch"],
                "Push it to main",
                "can't be undone: pushes to main",
            ),
            (&["Shall I tag it?"], "Yes, go ahead", "tags a release"),
            // Anything else that names one only mentions it.
            (&["Merge #12?"], "No, hold it", "mentions a merge"),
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
            (&["Delete it?"], "No, keep it", "mentions a delete"),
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
            (
                "Old photos",
                "Delete them?",
                "No, keep them",
                "mentions a delete",
            ),
        ] {
            assert_eq!(says(label, &[label, ask], reply), want, "{label} {reply}");
        }
    }
}
