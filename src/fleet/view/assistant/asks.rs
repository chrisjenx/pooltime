//! The question before an answer goes out that the owner must agree to once more: what sending it
//! does, by the words of the answer and of what it answers, never by the judge's. An act is named as
//! done ("merges #12") only for a plain yes to a question that asks to do it or an answer that says
//! only that; anything else that names one says "mentions a merge".

use super::home::clip;
use super::one_line;
use crate::fleet::guess::{self, act, words_at, CANT_UNDO};
use crate::fleet::server::assistant::act::first_word;
use crate::fleet::server::assistant::rules::KEYWORD_SCREEN;

/// What is said before `y`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Asks {
    /// Why the server refused it before, when it is sent all the same.
    pub refused: Option<String>,
    /// Whose or what kind of decision it is ("your product call").
    pub call: Option<String>,
    /// What it does can't be undone.
    pub for_good: bool,
    /// What it does, the first the one that counts most.
    pub acts: Vec<String>,
    /// What `y` does besides sending, when that is one thing.
    pub verb: Option<&'static str>,
    /// How many of the answers are the assistant's guess.
    pub guesses: usize,
}

/// What is sent: a reply, or this many answers.
pub(super) enum Sends<'a> {
    Reply(&'a str),
    Answers(usize),
}

impl Asks {
    /// The question in `room` characters. What it does is the last to give way.
    pub(super) fn line(&self, sends: &Sends, room: usize) -> String {
        let guess = match (self.guesses, sends) {
            (0, _) => None,
            (_, Sends::Reply(_)) => Some("my guess".to_owned()),
            (1, _) => Some("1 guess of mine".to_owned()),
            (n, _) => Some(format!("{n} guesses of mine")),
        };
        let cut = |max: usize| {
            self.acts.first().map(|a| match self.acts.len() {
                1 => title_cut(a, max),
                n => format!("{} +{} more", title_cut(a, max), n - 1),
            })
        };
        let first = cut(usize::MAX);
        let all = (!self.acts.is_empty()).then(|| self.acts.join(", "));
        let lead = |refused: bool,
                    call: bool,
                    good: bool,
                    acts: &Option<String>,
                    guess: &Option<String>| {
            let mut out: Vec<String> = Vec::new();
            out.extend(self.refused.clone().filter(|_| refused));
            // With nothing else to say, whose call it is.
            let only = acts.is_none() && self.refused.is_none() && !self.for_good;
            out.extend(self.call.clone().filter(|_| call || only));
            let good = self.for_good && (good || acts.is_none());
            out.extend(good.then(|| "can't be undone".to_owned()));
            out.extend(acts.clone());
            out.extend(guess.clone());
            out.join(", ")
        };
        // The act stays on the key at every size.
        let keys = |long: bool| match self.verb {
            Some(v) if long => format!("? y {v} and send · n cancel"),
            Some(v) => format!("? y {v} · n cancel"),
            None => "? y send · n cancel".to_owned(),
        };
        let n = |s: &str| s.chars().count();
        let fits = |lead: String, keys: String| {
            let what = match sends {
                Sends::Answers(n) => format!(": send these {n} answers"),
                Sends::Reply(r) => {
                    let words = one_line(r);
                    let left = room.saturating_sub(n(&lead) + n(&keys) + n(": send \"\""));
                    if left < n(&words).min(12) {
                        return None;
                    }
                    format!(": send \"{}\"", clip(&words, left))
                }
            };
            let line = format!("{lead}{what}{keys}");
            (n(&line) <= room).then_some(line)
        };
        let steps = [
            (lead(true, true, true, &all, &guess), true),
            (lead(true, false, true, &all, &guess), true),
            (lead(true, false, true, &all, &guess), false),
            (lead(false, false, true, &all, &guess), false),
            (lead(false, false, true, &all, &None), false),
        ];
        // The title is cut before "can't be undone" goes.
        let shorter = (TITLE_MIN..40).rev();
        let shorter = shorter.map(|max| (lead(false, false, true, &cut(max), &None), false));
        let last = [
            (lead(false, false, false, &all, &None), false),
            (lead(false, false, false, &first, &None), false),
        ];
        for (lead, long) in steps.into_iter().chain(shorter).chain(last) {
            if let Some(line) = fits(lead, keys(long)) {
                return line;
            }
        }
        // Not even what is sent has room: it is on the lines above.
        let lead = lead(false, false, false, &cut(TITLE_MIN), &None);
        for keys in [keys(false), "? y · n".to_owned()] {
            if n(&lead) + n(&keys) <= room {
                return format!("{lead}{keys}");
            }
        }
        lead
    }
}

/// The least of a title that still tells it.
const TITLE_MIN: usize = 8;

/// `act` with the title it quotes in at most `max` characters.
fn title_cut(act: &str, max: usize) -> String {
    match (act.find('"'), act.rfind('"')) {
        (Some(from), Some(to)) if from < to => {
            let title = clip(&act[from + 1..to], max);
            format!("{}{title}{}", &act[..=from], &act[to..])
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

/// What sending `units` does or names, in code's words.
#[derive(Default)]
pub(super) struct Named {
    /// What it does for sure, then what only comes up ("mentions a merge").
    pub acts: Vec<String>,
    /// What `y` does besides sending: the one thing it does, with nothing unclear beside it.
    pub verb: Option<&'static str>,
    /// Something it does for sure can't be undone. A merge and a sign-off are said as they are.
    pub for_good: bool,
    /// Only a sign-off.
    pub signs: bool,
}

/// `soft`: also the words of the keyword screen that can be taken back, where nothing else is
/// named.
pub(super) fn named(units: &[Unit], soft: bool) -> Named {
    let mut found: Vec<(&'static str, String, bool)> = Vec::new();
    for u in units {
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
            if !found.iter().any(|(_, t, _)| *t == text) {
                found.push((word, text, sure));
            }
        }
    }
    let any = found.iter().any(|(w, ..)| lasting(w));
    found.retain(|(w, ..)| if any { lasting(w) } else { soft });
    found.sort_by_key(|(.., sure)| !sure);
    let verb = match found[..] {
        [(w, _, true)] => verb(w),
        _ => None,
    };
    let for_good = |w: &str| lasting(w) && !["merge", SIGNS].contains(&w);
    if let [(w, text, true)] = &mut found[..] {
        let of = units.iter().find(|u| does(u, w)).map(|u| u.label.trim());
        let of = of.filter(|l| !l.is_empty() && !by_number(w));
        if let Some(label) = of.filter(|_| verb.is_some() && for_good(w)) {
            // The key has the verb.
            *text = format!("\"{label}\"");
        }
    }
    Named {
        verb,
        for_good: found.iter().any(|(w, _, sure)| *sure && for_good(w)),
        signs: !found.is_empty() && found.iter().all(|(w, ..)| *w == SIGNS),
        acts: found.into_iter().map(|(_, t, _)| t).collect(),
    }
}

/// How `word` is named where it only comes up.
pub(super) fn mention(word: &str) -> &'static str {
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

/// What `y` does besides sending.
fn verb(word: &str) -> Option<&'static str> {
    Some(match word {
        "merge" => "merge",
        "release" => "release",
        "deploy" => "deploy",
        "publish" => "publish",
        "delete" | "rm -rf" | "rm -fr" | "rm -r" => "delete",
        "purge" => "purge",
        "migrate" => "migrate",
        "force-push" | "force push" | "push --force" | "push -f" => "force-push",
        "push to main" => "push",
        "reset --hard" => "reset",
        "wipe" | "erase" => "wipe",
        "overwrite" => "overwrite",
        "revoke" => "revoke",
        "go live" | "goes live" | "going live" | "went live" | "to production" => "go live",
        "roll out" | "rollout" => "roll out",
        "destroy" => "destroy",
        "land" => "land",
        "reset" => "reset",
        "turn off" => "turn off",
        "remove" => "remove",
        "refund" => "refund",
        "pay" | "buy" | "purchase" => "pay",
        "submit" => "submit",
        "subscribe" => "subscribe",
        "drop table" | "drop the table" | "drop database" | "drop the database" => "drop",
        SIGNS => "sign off",
        // "cancel" is what `n` does; the rest only send.
        _ => return None,
    })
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
    let label = u.label.trim();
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
        let n = named(&[unit], true);
        let good = if n.for_good { "for good: " } else { "" };
        match n.verb {
            Some(v) => format!("{good}{} / {v}", n.acts.join(", ")),
            None => format!("{good}{}", n.acts.join(", ")),
        }
    }

    #[test]
    fn an_answer_says_what_it_does_only_when_it_does_it_for_sure() {
        for (asked, reply, want) in [
            // It opens with the verb, or is a plain yes to a question about it.
            (
                &["Merge #12", "Merge it now?"][..],
                "Yes, merge it",
                "merges #12 / merge",
            ),
            (&["Merge #12?"], "Yes", "merges #12 / merge"),
            (&["Merge #12?"], "Go ahead", "merges #12 / merge"),
            (&["Shall I merge #12?"], "Yes please", "merges #12 / merge"),
            (&["Is #12 OK to merge?"], "OK", "merges #12 / merge"),
            (&["Merge #12?"], "Squash and merge", "merges #12 / merge"),
            (&["What now?"], "Merge it", "merges / merge"),
            (&["Merge #12?"], "Merge the other one", "mentions a merge"),
            (&["Merge #12?"], "Merge PR #12 now", "merges #12 / merge"),
            (&["Can I merge #12?"], "Yes", "merges #12 / merge"),
            (
                &["What now?"],
                "Delete them",
                "for good: deletes data / delete",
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
            (&["Want me to merge #12?"], "Yes", "merges #12 / merge"),
            // A plain no to a question about it leaves nothing to say.
            (&["Merge #12?"], "No", ""),
            (&["Merge #12?"], "Merge #13", "merges #13 / merge"),
            (&["Merge #12 and #13?"], "Yes", "merges / merge"),
            (
                &["The branch"],
                "Push it to main",
                "for good: pushes to main / push",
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
            // Both are said, and the key promises neither.
            (
                &["What next?"],
                "Merge it and delete the branch",
                "mentions a merge, mentions a delete",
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
                "for good: \"Old photos\" / delete",
            ),
            // The label is said whole: the key has the verb.
            (
                "Delete old photos",
                "Delete them for good?",
                "Yes",
                "for good: \"Delete old photos\" / delete",
            ),
            (
                "",
                "Delete them for good?",
                "Yes",
                "for good: deletes data / delete",
            ),
            (
                "Test data",
                "Wipe it?",
                "Yes, wipe it",
                "for good: \"Test data\" / wipe",
            ),
            (
                "Map drawing",
                "Is the drawing signed off?",
                "Yes, signed off",
                "signs off \"Map drawing\" / sign off",
            ),
            (
                "Map drawing",
                "Do you sign off the drawing?",
                "Yes",
                "signs off \"Map drawing\" / sign off",
            ),
            (
                "Region",
                "Go live in the north?",
                "Go live",
                "for good: \"Region\" / go live",
            ),
            ("Old photos", "Delete them?", "No, keep them", ""),
        ] {
            assert_eq!(says(label, &[label, ask], reply), want, "{label} {reply}");
        }
    }

    #[test]
    fn what_it_does_is_the_last_to_give_way() {
        let a = Asks {
            refused: None,
            call: Some("your call".into()),
            for_good: false,
            acts: vec!["merges #5120".into()],
            verb: Some("merge"),
            guesses: 0,
        };
        let two = Sends::Answers(2);
        assert_eq!(
            a.line(&two, 76),
            "your call, merges #5120: send these 2 answers? y merge and send · n cancel"
        );
        let good = Asks {
            call: None,
            for_good: true,
            acts: vec!["\"Old photos\"".into()],
            verb: Some("delete"),
            ..a.clone()
        };
        let line = "can't be undone, \"Old photos\": send these 2 answers?";
        assert_eq!(
            good.line(&two, 116),
            format!("{line} y delete and send · n cancel")
        );
        // The key is shortened first, and keeps the act.
        assert_eq!(good.line(&two, 74), format!("{line} y delete · n cancel"));
        // Then the title is cut, before "can't be undone" goes.
        let long = Asks {
            acts: vec!["\"Photos of the old kettle page\"".into()],
            ..good.clone()
        };
        assert_eq!(
            long.line(&Sends::Reply("Yes, delete them"), 78),
            "can't be undone, \"Photos of the…\": send \"Yes, delete…\"? y delete · n cancel"
        );
        // Whose call it is goes before the key does.
        let signs = Asks {
            call: Some("your design call".into()),
            acts: vec!["signs off \"Map\"".into()],
            verb: Some("sign off"),
            guesses: 1,
            ..a.clone()
        };
        assert_eq!(
            signs.line(&Sends::Answers(3), 78),
            "signs off \"Map\", 1 guess of mine: send these 3 answers? y sign off · n cancel"
        );
        let many = Asks {
            refused: Some("it has moved on".into()),
            acts: vec!["merges #5120".into(), "mentions a delete".into()],
            verb: None,
            guesses: 1,
            ..a.clone()
        };
        let reply = Sends::Reply("Merge it, and then delete all that is left of the branch");
        for room in 34..140 {
            for (asks, act) in [
                (&a, "merges #5120"),
                (&many, "merges #5120"),
                (&good, "\"Old"),
                (&signs, "signs off \"Map\""),
            ] {
                for sends in [&two, &reply] {
                    let line = asks.line(sends, room);
                    assert!(line.contains(act), "{room}: {line}");
                    assert!(line.chars().count() <= room, "{room}: {line}");
                    assert!(line.contains("? y"), "{room}: {line}");
                }
            }
        }
    }
}
