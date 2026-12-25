//! The dialog of a decision nobody read: its session's own question and options, or yes and no
//! where that is all it asks. Nothing is picked, and of what it has only yes and no are ours.

use super::super::block::without_options;
use super::super::{asked, one_line, AItem};
use crate::fleet::guess;
use crate::fleet::proto::{DialogOption, DialogQuestion, Whose};
use pooltime_plugin::Peek;

/// The most options of a list that are made ones: a number picks each, and one is left for the
/// owner's own words.
const MOST: usize = 8;

/// The questions of `i`; `peek`: what its session shows now. None where it asked nothing.
pub(super) fn made(i: &AItem, peek: Option<&Peek>) -> Vec<DialogQuestion> {
    let dialog = |header: &Option<String>, question: &str, multi_select, options| DialogQuestion {
        header: header.clone().unwrap_or_default(),
        question: question.to_owned(),
        multi_select,
        options,
        ..DialogQuestion::default()
    };
    let kept = i.asked.iter().flat_map(|a| &a.dialog).map(|q| {
        let of = q.options.iter().take(MOST);
        let of = of.map(|o| option(&o.label, o.description.as_deref()));
        dialog(&q.header, &q.question, q.multi_select, of.collect())
    });
    let shown = asked(peek).iter().map(|q| {
        let of = q.options.iter().take(MOST);
        let of = of.map(|o| option(&o.label, o.description.as_deref()));
        dialog(&q.header, &q.question, q.multi_select, of.collect())
    });
    let own: Vec<DialogQuestion> = kept.collect();
    let own = if own.is_empty() { shown.collect() } else { own };
    if !own.is_empty() {
        return own;
    }
    let quote = i.asked.as_deref().and_then(|a| a.quote.as_deref());
    let question = quote.or(i.question.as_deref().map(without_options));
    let Some(question) = question.map(str::trim).filter(|q| !q.is_empty()) else {
        return Vec::new();
    };
    let text = i.asked.as_deref().map_or("", |a| a.text.as_str());
    let list = match chooses(question) {
        true => listed(text, question),
        false => Vec::new(),
    };
    let (options, whose) = match yes_no(question) {
        _ if list.len() > 1 => (list, Whose::ItsList),
        Some([yes, no]) => (vec![option(yes, None), option(no, None)], Whose::MyOptions),
        None => (Vec::new(), Whose::Its),
    };
    vec![DialogQuestion {
        question: question.to_owned(),
        whose,
        options,
        ..DialogQuestion::default()
    }]
}

fn option(label: &str, description: Option<&str>) -> DialogOption {
    DialogOption {
        label: label.to_owned(),
        description: description.map(str::to_owned),
        ..DialogOption::default()
    }
}

fn words(question: &str) -> Vec<String> {
    let all = guess::words_at(question).into_iter();
    all.map(|(_, w)| w.replace('’', "'")).collect()
}

/// Whether `question` asks to choose from what is listed.
fn chooses(question: &str) -> bool {
    const WORDS: [&str; 6] = ["which", "pick", "choose", "prefer", "option", "options"];
    words(question).iter().any(|w| WORDS.contains(&w.as_str()))
}

/// What says yes and no to `question`; `None` where a bare yes could mean either.
fn yes_no(question: &str) -> Option<[&'static str; 2]> {
    const TURNS: [&str; 6] = ["not", "mind", "object", "unless", "or", "without"];
    const ASKS: [&str; 22] = [
        "is", "are", "was", "were", "do", "does", "did", "has", "have", "can", "could", "will",
        "would", "should", "shall", "may", "am", "want", "ok", "okay", "ready", "happy",
    ];
    let all = words(question);
    let first = all.first()?.as_str();
    let turns = |w: &String| TURNS.contains(&w.as_str()) || w.ends_with("n't");
    if !question.ends_with('?') || !ASKS.contains(&first) || all.iter().any(turns) {
        return None;
    }
    let said = format!(" {} ", all.join(" "));
    // What the session would do itself.
    let does = [
        " shall i ",
        " should i ",
        " may i ",
        " can i ",
        " want me to ",
        " like me to ",
        " shall we ",
        " ok to ",
        " okay to ",
        " ok if i ",
        " okay if i ",
    ];
    Some(match does.iter().any(|d| said.contains(d)) {
        true => ["Yes, go ahead", "No, leave it"],
        false => ["Yes", "No"],
    })
}

/// The items of the last list of `text` before `question`: each as it is written, up to where it
/// explains itself.
fn listed(text: &str, question: &str) -> Vec<DialogOption> {
    let before = text.rfind(question).map_or(text, |at| &text[..at]);
    let mut list: Vec<String> = Vec::new();
    let mut ended = false;
    for l in before.lines() {
        let Some(item) = item_of(l) else {
            // A blank line, or a wrapped one, is no end of it.
            if l.starts_with(' ') && !l.trim().is_empty() && !list.is_empty() && !ended {
                if let Some(last) = list.last_mut() {
                    last.push(' ');
                    last.push_str(l.trim());
                }
            } else {
                ended |= !l.trim().is_empty();
            }
            continue;
        };
        if std::mem::take(&mut ended) {
            list.clear();
        }
        list.push(item);
    }
    if list.len() > MOST {
        return Vec::new();
    }
    let of = |t: &String| {
        let t = t.replace("**", "").replace('`', "");
        let ends = [": ", " — ", " – ", " - "];
        let at = ends
            .iter()
            .filter_map(|e| Some((t.find(e)?, e.len())))
            .min();
        match at.filter(|(at, _)| *at > 3) {
            Some((at, n)) => option(t[..at].trim(), Some(one_line(&t[at + n..]).as_str())),
            None => option(one_line(&t).trim_end_matches('.'), None),
        }
    };
    list.iter().map(of).collect()
}

/// The text of a list item: without its dash, or the number that is only its place; a letter is
/// what the session calls it.
fn item_of(line: &str) -> Option<String> {
    let l = line.strip_prefix("  ").unwrap_or(line);
    let bare = ["- ", "* ", "• "].iter().find_map(|m| l.strip_prefix(m));
    if let Some(t) = bare {
        return Some(t.trim().to_owned());
    }
    let l = l.trim_start_matches("**");
    let (mark, rest) = l.split_once([')', '.'])?;
    let rest = rest.trim_start_matches("**").strip_prefix(' ')?.trim();
    let digits = !mark.is_empty() && mark.len() < 3 && mark.bytes().all(|b| b.is_ascii_digit());
    let letter = mark.len() == 1 && mark.bytes().all(|b| b.is_ascii_uppercase());
    match (digits, letter) {
        (true, _) => Some(rest.to_owned()),
        (_, true) => Some(format!("{mark}) {rest}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(all: &[DialogOption]) -> Vec<&str> {
        all.iter().map(|o| o.label.as_str()).collect()
    }

    #[test]
    fn only_a_question_that_yes_answers_has_yes_and_no() {
        let go = Some(["Yes, go ahead", "No, leave it"]);
        let plain = Some(["Yes", "No"]);
        for (q, want) in [
            ("Shall I merge it now?", go),
            ("Do you want me to rename the page?", go),
            ("OK to start on the footer?", go),
            ("Is the footer the one from March?", plain),
            ("Are the two photos fine?", plain),
            // A bare yes could mean either.
            ("Shall I keep it or drop it?", None),
            ("Do you mind if I drop it?", None),
            ("Shouldn’t the footer stay?", None),
            ("Is it fine not to test this?", None),
            ("Any objections?", None),
            ("What should the page say?", None),
            ("Tell me when the photos are there.", None),
        ] {
            assert_eq!(yes_no(q), want, "{q}");
        }
    }

    #[test]
    fn a_list_before_which_is_its_options() {
        let q = "Which one should I build?";
        let text = format!(
            "Done so far:\n\n- the header\n- the footer\n\nThe page can open with:\n\n\
             - **A)** the last five searches: kept in the browser\n- B) the best sellers\n  of last \
             week\n\n{q}"
        );
        let all = listed(&text, q);
        assert_eq!(
            labels(&all),
            [
                "A) the last five searches",
                "B) the best sellers of last week"
            ]
        );
        assert_eq!(all[0].description.as_deref(), Some("kept in the browser"));
        let text = format!("1. Grid of four\n2. One large photo.\n\n{q}");
        assert_eq!(
            labels(&listed(&text, q)),
            ["Grid of four", "One large photo"]
        );
        // More than numbers can pick is no list of options.
        let long: String = (0..12).map(|n| format!("- thing {n}\n")).collect();
        assert!(listed(&format!("{long}\n{q}"), q).is_empty());
    }
}
