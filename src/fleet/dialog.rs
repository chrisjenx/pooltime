//! An answer to a session's question dialog (Claude Code's `AskUserQuestion`), question by
//! question: what a view sends ([`DialogAnswer`]), checked against the dialog, as the text it is
//! sent as where nothing takes it by question, and as what Claude Code's `PermissionRequest` hook
//! prints to answer the dialog ([`output`]).
//!
//! Claude Code loses the question when an answer has the wrong type, so everything is checked
//! before it is printed.

use pooltime_plugin::Question;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::claude::peek::HIDDEN;
use super::looks::unseen;

/// The tool whose dialog this is, and the hook that answers it beside the open dialog.
pub const TOOL: &str = "AskUserQuestion";
pub const EVENT: &str = "PermissionRequest";

/// How Claude Code puts an open dialog in what a session `needs`: the question and its options
/// follow.
pub const LINE: &str = "answer:";

pub fn is_line(needs: &str) -> bool {
    needs.trim_start().starts_with(LINE)
}

/// The answer to one question of a dialog. A question that is skipped has none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DialogAnswer {
    /// The question, as the item or the peek shows it.
    pub question: String,
    /// The labels picked, as shown: one, unless the question takes several.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub picked: Vec<String>,
    /// The owner's own words, in place of a pick or (where it takes several) beside them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
    /// A note that goes with the answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `text` as the answer to `q`: the options it names, where it is nothing but them (several with
/// `, ` between them where the question takes that), else the owner's words, after any such options.
pub fn from_text(q: &Question, text: &str) -> DialogAnswer {
    let mut rest = text.trim();
    let mut picked: Vec<String> = Vec::new();
    while !rest.is_empty() {
        let fits = |label: &str| {
            let after = rest.strip_prefix(label).filter(|_| !label.is_empty())?;
            match after.strip_prefix(", ") {
                Some(more) if q.multi_select => Some(more.trim_start()),
                _ => after.is_empty().then_some(""),
            }
        };
        let labels = q.options.iter().map(|o| o.label.as_str());
        let named = labels.filter(|l| !picked.iter().any(|p| p == l));
        // The longest: one label can be the start of another.
        let Some((label, more)) = named
            .filter_map(|l| Some((l, fits(l)?)))
            .max_by_key(|(l, _)| l.len())
        else {
            break;
        };
        picked.push(label.to_owned());
        rest = more;
    }
    DialogAnswer {
        question: q.question.clone(),
        picked,
        words: (!rest.is_empty()).then(|| rest.to_owned()),
        note: None,
    }
}

/// Not one that only holds what shows as nothing, such as a zero-width space.
fn said(text: &Option<String>) -> Option<&str> {
    let shows = |c: char| !c.is_whitespace() && !c.is_control() && !unseen(c);
    (text.as_deref().map(str::trim)).filter(|t| t.chars().any(shows))
}

impl DialogAnswer {
    pub fn words(&self) -> Option<&str> {
        said(&self.words)
    }

    pub fn note(&self) -> Option<&str> {
        said(&self.note)
    }

    /// The labels and the words, as the dialog itself puts them together. With several to pick,
    /// one that holds a comma or a quote is written as a JSON string, as it would read as two.
    fn value(&self, labels: &[&str], several: bool) -> String {
        let part = |p: &str| match several && p.contains([',', '"']) {
            true => Value::from(p).to_string(),
            false => p.to_owned(),
        };
        let parts = labels.iter().copied().chain(self.words());
        parts.map(part).collect::<Vec<_>>().join(", ")
    }
}

/// Whether each question can be told from the others, which its answer goes by.
pub fn distinct(questions: &[Question]) -> bool {
    let mut seen = std::collections::HashSet::new();
    !questions.is_empty()
        && (questions.iter()).all(|q| !q.question.trim().is_empty() && seen.insert(&q.question))
}

/// The label of option `o` of a question as the tool was called with it.
fn raw_label(question: &Value, o: usize) -> Option<&str> {
    question.get("options")?.get(o)?.get("label")?.as_str()
}

/// Whether option `o` of the question `raw`, seen as `shown`, looks like another option that says
/// something else: they differ in what is hidden.
fn looks_like_another(raw: &Value, shown: &Question, o: usize) -> bool {
    let same = |i: usize| shown.options[i].label == shown.options[o].label;
    (0..shown.options.len()).any(|i| same(i) && raw_label(raw, i) != raw_label(raw, o))
}

/// Whether a pick says which option is meant, in every one of the `raw` questions, seen as `shown`.
pub fn options_apart(raw: &Value, shown: &[Question]) -> bool {
    (shown.iter().enumerate()).all(|(i, q)| {
        (raw.get(i)).is_some_and(|r| (0..q.options.len()).all(|o| !looks_like_another(r, q, o)))
    })
}

/// Whether `answers` pick a label that hides something. Only the session's machine can fill that
/// in, so it is no answer in a message.
pub fn picks_hidden(answers: &[DialogAnswer]) -> bool {
    (answers.iter().flat_map(|a| &a.picked)).any(|l| l.contains(HIDDEN))
}

/// Whether something of what the dialog asks is hidden from a view.
pub fn hides(questions: &[Question]) -> bool {
    let hidden = |t: &str| t.contains(HIDDEN);
    (questions.iter()).any(|q| hidden(&q.question) || q.options.iter().any(|o| hidden(&o.label)))
}

/// Which question each of `answers` is for and which options it picks, by their places. Says what
/// is wrong with the first that doesn't fit the dialog.
pub fn places(
    questions: &[Question],
    answers: &[DialogAnswer],
) -> Result<Vec<(usize, Vec<usize>)>, String> {
    if answers.is_empty() {
        return Err("no question is answered".into());
    }
    let mut out: Vec<(usize, Vec<usize>)> = Vec::new();
    for a in answers {
        let mut at = (questions.iter().enumerate()).filter(|(_, q)| q.question == a.question);
        let (Some((i, q)), None) = (at.next(), at.next()) else {
            return Err("an answer names no question of that dialog".into());
        };
        if out.iter().any(|(seen, _)| *seen == i) {
            return Err("a question has two answers".into());
        }
        let mut picks = Vec::new();
        for label in &a.picked {
            let Some(o) = q.options.iter().position(|o| o.label == *label) else {
                return Err("a picked label is not one of its question's".into());
            };
            if picks.contains(&o) {
                return Err("an option is picked twice".into());
            }
            picks.push(o);
        }
        match picks.len() + usize::from(a.words().is_some()) {
            0 => {
                return Err("an answer needs a pick or words; leave out a skipped question".into())
            }
            1 => {}
            _ if q.multi_select => {}
            _ => return Err("that question takes one answer".into()),
        }
        out.push((i, picks));
    }
    Ok(out)
}

/// Checked answers, by the question's own text: what the hook is handed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Given {
    pub answers: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub notes: Map<String, Value>,
}

/// `answers`, checked against the dialog with these `raw` questions (the tool's input), which a
/// view was shown as `shown`: that is redacted, and only `raw`'s own words name a question.
pub fn given(raw: &Value, shown: &[Question], answers: &[DialogAnswer]) -> Result<Given, String> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let unread = || "that dialog can't be read".to_owned();
    let mut out = Given::default();
    for ((i, picks), a) in places(shown, answers)?.into_iter().zip(answers) {
        let q = raw.get(i).ok_or_else(unread)?;
        let name = text(q, "question").ok_or_else(unread)?;
        if picks.iter().any(|o| looks_like_another(q, &shown[i], *o)) {
            return Err("two of its options look the same".into());
        }
        let labels: Option<Vec<&str>> = picks.iter().map(|o| raw_label(q, *o)).collect();
        let labels = labels.ok_or_else(unread)?;
        let value = a.value(&labels, shown[i].multi_select);
        if let Some(note) = a.note() {
            out.notes.insert(name.clone(), note.into());
        }
        if out.answers.insert(name, value.into()).is_some() {
            return Err("two of its questions are the same".into());
        }
    }
    Ok(out)
}

/// What the hook prints to answer the dialog it was started for with `input` (the tool's input).
/// `None` when anything about it is not as Claude Code takes it: then nothing is printed, and the
/// dialog stays open.
pub fn output(input: &Value, given: &Given) -> Option<Value> {
    let questions = input.get("questions")?;
    let names: Vec<&str> = (questions.as_array()?.iter())
        .map(|q| q.get("question")?.as_str())
        .collect::<Option<_>>()?;
    let fits = |m: &Map<String, Value>| {
        (m.iter()).all(|(k, v)| {
            names.iter().filter(|n| *n == k).count() == 1
                && v.as_str().is_some_and(|v| !v.trim().is_empty())
        })
    };
    let noted = |k: &String| given.answers.contains_key(k);
    if given.answers.is_empty()
        || !fits(&given.answers)
        || !fits(&given.notes)
        || !given.notes.keys().all(noted)
    {
        return None;
    }
    let mut updated = json!({"questions": questions, "answers": given.answers});
    if !given.notes.is_empty() {
        let notes = given.notes.iter();
        updated["annotations"] = notes
            .map(|(q, n)| (q.clone(), json!({"notes": n})))
            .collect::<Map<_, _>>()
            .into();
    }
    Some(json!({"hookSpecificOutput": {
        "hookEventName": EVENT,
        "decision": {"behavior": "allow", "updatedInput": updated},
    }}))
}

/// `answers` as one message, for where nothing takes them by question: the answer alone to a
/// dialog's only question, else a line each, with the question's header.
pub fn as_text(questions: &[Question], answers: &[DialogAnswer]) -> String {
    let line = |a: &DialogAnswer| {
        let q = questions.iter().find(|q| q.question == a.question);
        let picked: Vec<&str> = a.picked.iter().map(String::as_str).collect();
        let mut said = a.value(&picked, q.is_some_and(|q| q.multi_select));
        if let Some(n) = a.note() {
            said.push_str(&format!(" — {n}"));
        }
        if questions.len() == 1 || (questions.is_empty() && answers.len() == 1) {
            return said;
        }
        let header = q.and_then(|q| said_header(q));
        format!("{}: {said}", header.unwrap_or(&a.question))
    };
    answers.iter().map(line).collect::<Vec<_>>().join("\n")
}

fn said_header(q: &Question) -> Option<&str> {
    said(&q.header)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pooltime_plugin::QuestionOption;

    fn q(question: &str, header: &str, several: bool, labels: &[&str]) -> Question {
        Question {
            question: question.into(),
            header: Some(header.into()),
            multi_select: several,
            options: (labels.iter())
                .map(|l| QuestionOption {
                    label: (*l).into(),
                    ..Default::default()
                })
                .collect(),
        }
    }

    fn dialog() -> Vec<Question> {
        vec![
            q("Which color?", "Color", false, &["Red", "Blue"]),
            q("Which fruits?", "Fruits", true, &["Apple", "Plum"]),
            q("Which size?", "Size", false, &["S", "M"]),
        ]
    }

    #[test]
    fn a_text_is_the_options_it_names_or_words() {
        let one = q("Which color?", "Color", false, &["Red", "Red, dark"]);
        let many = q("Which fruits?", "Fruits", true, &["Apple", "Plum"]);
        for (q, text, picked, words) in [
            (&one, " Red ", vec!["Red"], None),
            (&one, "Red, dark", vec!["Red, dark"], None),
            (&one, "Red, but light", vec![], Some("Red, but light")),
            (&one, "Reddish", vec![], Some("Reddish")),
            (&many, "Plum, Apple", vec!["Plum", "Apple"], None),
            (&many, "Plum, a ripe one", vec!["Plum"], Some("a ripe one")),
            (&many, "Plum, Plum", vec!["Plum"], Some("Plum")),
            (&many, "None", vec![], Some("None")),
        ] {
            let a = from_text(q, text);
            let got: Vec<&str> = a.picked.iter().map(String::as_str).collect();
            assert_eq!((got, a.words()), (picked, words), "{text}");
            assert_eq!(
                places(std::slice::from_ref(q), &[a]).map(|p| p.len()),
                Ok(1)
            );
        }
    }

    fn raw(questions: &[Question]) -> Value {
        let one = |q: &Question| {
            let options: Vec<Value> = q
                .options
                .iter()
                .map(|o| json!({"label": o.label, "description": "d"}))
                .collect();
            json!({"question": q.question, "header": q.header, "options": options,
                   "multiSelect": q.multi_select})
        };
        questions.iter().map(one).collect()
    }

    fn a(question: &str, picked: &[&str], words: Option<&str>, note: Option<&str>) -> DialogAnswer {
        DialogAnswer {
            question: question.into(),
            picked: picked.iter().map(|p| (*p).into()).collect(),
            words: words.map(Into::into),
            note: note.map(Into::into),
        }
    }

    #[test]
    fn each_question_gets_its_own_answer_and_a_skipped_one_none() {
        let shown = dialog();
        let raw = raw(&shown);
        let g = given(
            &raw,
            &shown,
            &[
                a(
                    "Which fruits?",
                    &["Plum", "Apple"],
                    Some("mango, ripe"),
                    None,
                ),
                a(
                    "Which color?",
                    &[],
                    Some(" dark green, please "),
                    Some("not too bright"),
                ),
            ],
        )
        .unwrap();
        let out = output(&json!({"questions": raw, "extra": 1}), &g).unwrap();
        assert_eq!(
            out,
            json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {
            "behavior": "allow", "updatedInput": {
                "questions": raw,
                "answers": {"Which fruits?": "Plum, Apple, \"mango, ripe\"",
                            "Which color?": "dark green, please"},
                "annotations": {"Which color?": {"notes": "not too bright"}},
            }}}})
        );
        let g = given(&raw, &shown, &[a("Which size?", &["M"], None, Some("  "))]).unwrap();
        let out = output(&json!({"questions": raw}), &g).unwrap();
        let updated = &out["hookSpecificOutput"]["decision"]["updatedInput"];
        assert_eq!(updated["answers"], json!({"Which size?": "M"}));
        assert!(updated.get("annotations").is_none());
    }

    #[test]
    fn words_that_show_nothing_are_no_answer() {
        let nothing = Some("\u{200b} \u{feff}\u{2060}");
        let e = places(&dialog(), &[a("Which color?", &[], nothing, None)]).unwrap_err();
        assert!(e.contains("a pick or words"), "{e}");
        let picked = a("Which color?", &["Red"], nothing, nothing);
        assert_eq!((picked.words(), picked.note()), (None, None));
        // Beside something that shows they stay.
        let joined = a("Which color?", &[], Some("👩\u{200d}💻"), None);
        assert_eq!(joined.words(), Some("👩\u{200d}💻"));
    }

    #[test]
    fn an_answer_that_does_not_fit_the_dialog_is_refused() {
        let shown = dialog();
        for (answers, why) in [
            (vec![], "no question"),
            (
                vec![a("Which colour?", &["Red"], None, None)],
                "names no question",
            ),
            (
                vec![a("Which color?", &["Green"], None, None)],
                "not one of",
            ),
            (
                vec![a("Which color?", &["Red", "Blue"], None, None)],
                "takes one",
            ),
            (
                vec![a("Which color?", &["Red"], Some("dark"), None)],
                "takes one",
            ),
            (
                vec![a("Which fruits?", &["Plum", "Plum"], None, None)],
                "twice",
            ),
            (
                vec![a("Which color?", &[], Some("  "), Some("a note"))],
                "a pick or words",
            ),
            (
                vec![
                    a("Which color?", &["Red"], None, None),
                    a("Which color?", &["Blue"], None, None),
                ],
                "two answers",
            ),
        ] {
            let e = given(&raw(&shown), &shown, &answers).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
        // Two that can't be told apart.
        let twice = vec![shown[0].clone(), shown[0].clone()];
        assert!(!distinct(&twice) && distinct(&shown) && !distinct(&[]));
        assert!(given(
            &raw(&twice),
            &twice,
            &[a("Which color?", &["Red"], None, None)]
        )
        .is_err());
    }

    /// What a view was shown is redacted: the answer still names the question and its option.
    /// As the dialog of Claude Code 2.1.358 itself put these together, answered by hand.
    #[test]
    fn several_parts_are_quoted_as_the_dialog_does_it() {
        let value = |labels: &[&str], words, several| {
            a("Which fruits?", &[], Some(words), None).value(labels, several)
        };
        assert_eq!(
            value(&["Apple"], "figs, \"big\" dates", true),
            r#"Apple, "figs, \"big\" dates""#
        );
        assert_eq!(
            value(&["Apple, red"], "a \"big\" one", true),
            r#""Apple, red", "a \"big\" one""#
        );
        // The only answer to a question stays as it is.
        let words = "dark \"moss\" green, please";
        assert_eq!(value(&[], words, false), words);
    }

    #[test]
    fn a_redacted_question_is_answered_in_its_own_words() {
        let real = vec![q("Use key-abc?", "Key", false, &["Yes, key-abc", "No"])];
        let shown = vec![q("Use •••?", "Key", false, &["Yes, •••", "No"])];
        let g = given(
            &raw(&real),
            &shown,
            &[a("Use •••?", &["Yes, •••"], None, None)],
        )
        .unwrap();
        assert_eq!(g.answers["Use key-abc?"], "Yes, key-abc");
    }

    /// Two options that differ only in what is hidden look the same: nobody can say which was meant.
    #[test]
    fn a_pick_that_fits_two_options_is_refused() {
        let labels = ["Use key-abc", "Use key-xyz", "Neither"];
        let real = vec![q("Which key?", "Key", true, &labels)];
        let shown = vec![q(
            "Which key?",
            "Key",
            true,
            &["Use •••", "Use •••", "Neither"],
        )];
        let pick = |p: &[&str]| given(&raw(&real), &shown, &[a("Which key?", p, None, None)]);
        assert!(pick(&["Use •••"]).unwrap_err().contains("look the same"));
        assert!(pick(&["Neither", "Use •••"]).is_err());
        assert_eq!(pick(&["Neither"]).unwrap().answers["Which key?"], "Neither");
        // The same option twice: either is right.
        let twice = vec![q("Sure?", "Sure", false, &["Yes", "Yes"])];
        let g = given(&raw(&twice), &twice, &[a("Sure?", &["Yes"], None, None)]).unwrap();
        assert_eq!(g.answers["Sure?"], "Yes");
    }

    #[test]
    fn nothing_is_printed_that_claude_code_would_not_take() {
        let input = json!({"questions": raw(&dialog())});
        let of = |answers: Value, notes: Value| {
            let g: Given = serde_json::from_value(json!({"answers": answers, "notes": notes}))
                .expect("a reply of that shape");
            output(&input, &g)
        };
        assert!(of(json!({"Which color?": "Red"}), json!({})).is_some());
        for (answers, notes) in [
            (json!({}), json!({})),
            (json!({"Which color?": 1}), json!({})),
            (json!({"Which color?": ["Red"]}), json!({})),
            (json!({"Which color?": " "}), json!({})),
            (json!({"Which colour?": "Red"}), json!({})),
            (json!({"Which color?": "Red"}), json!({"Which color?": 3})),
            (json!({"Which color?": "Red"}), json!({"Which size?": "x"})),
        ] {
            assert_eq!(of(answers.clone(), notes), None, "{answers}");
        }
        let g = Given {
            answers: json!({"Which color?": "Red"}).as_object().unwrap().clone(),
            ..Given::default()
        };
        assert_eq!(output(&json!({}), &g), None);
        let twice =
            json!({"questions": [{"question": "Which color?"}, {"question": "Which color?"}]});
        assert_eq!(output(&twice, &g), None);
    }

    #[test]
    fn as_one_message_it_says_which_question_each_line_answers() {
        let all = dialog();
        let answers = [
            a("Which color?", &["Red"], None, Some("darker")),
            a("Which fruits?", &["Apple"], Some("a, b"), None),
        ];
        assert_eq!(
            as_text(&all, &answers),
            "Color: Red — darker\nFruits: Apple, \"a, b\""
        );
        assert_eq!(as_text(&all[..1], &answers[..1]), "Red — darker");
        assert_eq!(as_text(&all, &answers[..1]), "Color: Red — darker");
    }
}
