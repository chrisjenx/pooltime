//! A decision as Claude Code's question dialog ([`ItemBrief::dialog`]): whose words it is in, and
//! which options the assistant may pick. A judge proposes; everything here is decided by code, from
//! what the session itself wrote and from what the pick rests on, and only ever takes away.

use pooltime_plugin::Question;

use super::claude::peek::HIDDEN;
use super::guess;
use super::proto::{
    cut, one_line, AskType, BriefPart, DialogOption, DialogQuestion, ItemBrief, JudgeVerdict,
    OptionMeans, PickBasis, StallKind, Verdict, Whose,
};

/// The most questions a decision has, and the most options of one the assistant writes: as the tool.
pub const QUESTIONS: usize = 4;
pub const OPTIONS: usize = 4;
/// The longest header, question, description and reason of the assistant's.
const HEADER: usize = 20;
const QUESTION: usize = 300;
const DESCRIPTION: usize = 200;
const WHY: usize = 200;
/// The longest text of the session's that is passed through. A longer label is no answer.
const PASSED: usize = 2 * 1024;

/// The session's own dialog, word for word, with the picks of `judged`: those only where it has an
/// entry for each question. None where an option is too long to be sent as it is.
pub fn of_session(asked: &[Question], judged: &[DialogQuestion]) -> Vec<DialogQuestion> {
    let fits = |q: &Question| q.options.iter().all(|o| o.label.len() <= PASSED);
    if asked.len() > QUESTIONS || !asked.iter().all(fits) {
        return Vec::new();
    }
    let short = |t: &String| match t.len() <= PASSED {
        true => t.clone(),
        false => format!("{}…", &t[..t.floor_char_boundary(PASSED)]),
    };
    let same = judged.len() == asked.len();
    let of = |(n, q): (usize, &Question)| {
        let j = judged.get(n).filter(|_| same).cloned().unwrap_or_default();
        DialogQuestion {
            header: q.header.clone().unwrap_or_default(),
            question: short(&q.question),
            whose: Whose::Its,
            multi_select: q.multi_select,
            options: (q.options.iter())
                .map(|o| DialogOption {
                    label: o.label.clone(),
                    description: o.description.as_ref().map(short),
                    means: None,
                })
                .collect(),
            ..j
        }
    };
    asked.iter().enumerate().map(of).collect()
}

/// The dialog the judge made of what the session wrote (`message`). The words are the session's
/// where they stand there, whatever the judge says; its options are cut down to what can be sent.
pub fn of_text(judged: Vec<DialogQuestion>, message: &str) -> Vec<DialogQuestion> {
    // Also as it was made to be shown: this runs where the session is, and on the server again.
    let there = [flat(message), flat(&guess::no_home_paths(message))];
    let stands = |t: &str| !t.trim().is_empty() && there.iter().any(|m| m.contains(&flat(t)));
    let of = |mut q: DialogQuestion| {
        let mut options: Vec<DialogOption> = Vec::new();
        let mut pick = Vec::new();
        for (n, o) in q.options.iter().enumerate() {
            let label = guess::one_time(&one_line(&o.label));
            let new = !options
                .iter()
                .any(|h| flat(&h.label).eq_ignore_ascii_case(&flat(&label)));
            // One with a masked part would name nothing the session knows.
            let whole = !label.contains(HIDDEN) && label.chars().count() <= ItemBrief::OPTION_MAX;
            let fits = whole && options.len() < OPTIONS;
            if label.is_empty() || !new || !fits {
                continue;
            }
            if q.pick.contains(&n) {
                pick.push(options.len());
            }
            let said = o.description.as_deref().map(one_line);
            options.push(DialogOption {
                label,
                description: said.filter(|d| !d.is_empty()).map(|d| cut(d, DESCRIPTION)),
                means: o.means,
            });
        }
        let its = stands(&q.question);
        q.whose = match q.whose {
            Whose::NothingAsked => Whose::NothingAsked,
            // A bare "Yes" stands in many a message: that it is a list is the judge's to say.
            Whose::Its | Whose::ItsList
                if its && !options.is_empty() && options.iter().all(|o| stands(&o.label)) =>
            {
                Whose::ItsList
            }
            _ if its => Whose::MyOptions,
            _ => Whose::MyWording,
        };
        q.question = cut(one_line(&q.question), QUESTION);
        q.header = cut(one_line(&q.header), HEADER);
        (q.options, q.pick) = (options, pick);
        q
    };
    let mut all: Vec<DialogQuestion> = judged.into_iter().map(of).collect();
    all.retain(|q| !q.question.is_empty());
    all.truncate(QUESTIONS);
    all
}

/// `text` without its markdown, on one line, to find it in another.
fn flat(text: &str) -> String {
    let text = text.replace(['\u{2019}', '\u{2018}'], "'");
    let text = text.replace(['*', '`', '_', '#', '>', '\\'], "");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the server knows of an item when it decides on the picks.
#[derive(Clone, Copy, Debug)]
pub struct About<'a> {
    pub ask_type: AskType,
    pub stall: StallKind,
    /// The judge says that the answer can be undone, and points at words of the owner's.
    pub reversible: bool,
    pub cited: bool,
    /// Something has to be looked at first.
    pub look: bool,
    /// It wants the owner to do something themselves.
    pub job: bool,
    /// What is said around the question.
    pub around: &'a [&'a str],
}

/// Take from `dialog` every pick that may not stand, and say which questions last. A pick on a
/// rule stands; one on a past answer unless it is for something that can't be undone, where only a
/// merge is let through; a guess only for a question of taste that nothing here bars; what the
/// session itself recommends is no reason at all.
pub fn screen(dialog: &mut [DialogQuestion], of: &About) {
    let one = dialog.len() == 1;
    let kind = guess::barred_kind(of.ask_type, of.stall);
    let grave = !matches!(
        of.ask_type,
        AskType::None | AskType::Direction | AskType::Physical
    );
    for q in dialog {
        if of.job {
            for o in &mut q.options {
                o.means = o.means.or_else(|| means(&o.label));
            }
        }
        let rests = q.rests.take().map(|b| b.trim().to_lowercase());
        let signs = q.sign_off.take();
        let asked = [q.question.as_str(), q.header.as_str()];
        let direction = of.ask_type == AskType::Direction;
        let labels: Vec<&str> = q.options.iter().map(|o| o.label.as_str()).collect();
        let act = |t: &&str| !guess::all_acts(t).is_empty();
        let named = guess::names_act(&asked, direction) || labels.iter().any(act);
        let for_good = q.lasting || (one && (!of.reversible || grave));
        q.lasting = named || for_good;

        let had = !q.pick.is_empty();
        q.pick.sort_unstable();
        q.pick.dedup();
        q.pick.retain(|n| *n < q.options.len());
        if !q.multi_select && q.pick.len() > 1 {
            q.pick.clear();
        }
        let done = |n: &usize| q.options[*n].means == Some(OptionMeans::Done);
        if q.pick.iter().any(done) {
            q.pick.clear();
        }
        let mut no: Option<String> = None;
        if of.stall == StallKind::Permission {
            // Taken for a permission prompt: nothing is said on those.
            q.pick.clear();
            q.why = kind.map(capital);
        }
        if !q.pick.is_empty() {
            let picked: Vec<&str> = q.pick.iter().map(|n| labels[*n]).collect();
            let reply = picked.join(", ");
            let around: Vec<&str> = of.around.iter().copied().chain(labels.clone()).collect();
            let a = guess::Asked {
                asked: &asked,
                reply: &reply,
                around: &around,
                direction,
                for_good,
            };
            let ruled = match rests.as_deref() {
                Some("rule") => true,
                Some("precedent") => of.cited,
                _ => false,
            };
            let theirs = ItemBrief::grounded(rests.as_deref());
            if theirs {
                if !ruled && guess::needs_a_rule(&a, signs == Some(true)) {
                    no = Some(guess::barred(&a).unwrap_or_else(|| "this can't be undone.".into()));
                }
            } else if rests.as_deref() == Some("session") {
                no = Some(recommends(q));
            } else {
                // For good with no act named: the judge's word is enough to bar a guess.
                let lasts = || for_good.then(|| "this can't be undone.".to_owned());
                let look = || {
                    let signs = match signs {
                        Some(true) => true,
                        Some(false) => {
                            of.look
                                && [asked[0], asked[1], &reply]
                                    .into_iter()
                                    .any(guess::approves)
                        }
                        None => of.look,
                    };
                    signs.then(|| "a sign-off is yours, once you have seen it.".to_owned())
                };
                no = kind
                    .map(str::to_owned)
                    .or_else(|| guess::barred(&a))
                    .or_else(lasts)
                    .or_else(look);
            }
            q.basis = Some(match (ruled, rests.as_deref()) {
                (true, Some("rule")) => PickBasis::Rule,
                (true, _) => PickBasis::Answer,
                _ if theirs => PickBasis::Answer,
                _ => PickBasis::Guess,
            });
        }
        let why = q.why.take().map(|w| cut(one_line(&w), WHY));
        q.why = why.filter(|w| !w.is_empty());
        if no.is_some() {
            q.pick.clear();
        }
        if q.pick.is_empty() {
            q.basis = None;
            if of.job && of.ask_type == AskType::Physical {
                q.why = Some("This is yours to do.".into());
            } else if let Some(no) = no {
                q.why = Some(capital(&no));
            } else if had && of.stall != StallKind::Permission {
                // What it says argues for a pick that is no option.
                q.why = None;
            }
        }
    }
}

/// Why the session's own recommendation alone is no pick.
fn recommends(q: &DialogQuestion) -> String {
    let marked: Vec<String> = (q.options.iter().enumerate())
        .filter(|(_, o)| o.label.contains("(Recommended)"))
        .map(|(n, _)| (n + 1).to_string())
        .collect();
    match marked.is_empty() {
        true => "I have nothing of yours on this.".into(),
        false => format!(
            "It recommends {}; I have nothing of yours on this.",
            marked.join(" and ")
        ),
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    let first = c.next().map(|f| f.to_uppercase().to_string());
    first.unwrap_or_default() + c.as_str()
}

/// What an answer about a job says of it.
pub fn means(label: &str) -> Option<OptionMeans> {
    let l = flat(label).to_lowercase();
    let opens = |w: &&str| {
        l.strip_prefix(*w)
            .is_some_and(|r| !r.starts_with(char::is_alphanumeric))
    };
    const DONE: &[&str] = &[
        "done",
        "it's done",
        "all done",
        "i did",
        "i've done",
        "yes, done",
        "yes, it's done",
        "yes, i did",
        "already done",
    ];
    const LATER: &[&str] = &[
        "later",
        "not now",
        "not yet",
        "wait",
        "i'll do it",
        "remind me",
    ];
    if DONE.iter().any(opens) {
        Some(OptionMeans::Done)
    } else if LATER.iter().any(opens) {
        Some(OptionMeans::Later)
    } else {
        None
    }
}

/// The picks an older judge or an earlier look gave in `b`'s other fields, for a `dialog` of the
/// session's that has none. Each as it stands there, already screened.
pub fn carry(dialog: &mut [DialogQuestion], b: &ItemBrief) {
    let place = |q: &DialogQuestion, answer: &str| {
        let same = |o: &DialogOption| flat(&guess::plain(&o.label)) == flat(&guess::plain(answer));
        q.options.iter().position(same)
    };
    let basis = |b: Option<&str>| match b {
        Some("rule") => PickBasis::Rule,
        b if ItemBrief::grounded(b) => PickBasis::Answer,
        _ => PickBasis::Guess,
    };
    if let [q] = dialog {
        let reply = matches!(
            b.recommend_action.as_deref(),
            Some("reply" | ItemBrief::GUESS)
        );
        let reply = b.recommend_reply.as_deref().filter(|_| reply);
        if let Some(n) = reply.and_then(|r| place(q, r)) {
            q.pick = vec![n];
            q.basis = Some(basis(b.recommend_basis.as_deref()));
        }
        if b.recommend_action.is_some() {
            q.why.clone_from(&b.recommend_why);
        }
        return;
    }
    if dialog.len() != b.parts.len() {
        return;
    }
    for (q, p) in dialog.iter_mut().zip(&b.parts) {
        let answer = p.pick.and_then(|n| p.options.get(n));
        if let Some(n) = answer.and_then(|a| place(q, a)) {
            q.pick = vec![n];
            q.basis = Some(basis(p.basis.as_deref()));
        }
    }
}

/// The judge's answer `v` as [`JudgeVerdict`] reads it: what a pick rests on, in its own word, is
/// not what a view is told ([`DialogQuestion::rests`]).
pub fn from_judge(v: &mut serde_json::Value) {
    let all = v.get_mut("dialog").and_then(|d| d.as_array_mut());
    for q in all.into_iter().flatten().filter_map(|q| q.as_object_mut()) {
        q.remove("rests");
        if let Some(basis) = q.remove("basis") {
            q.insert("rests".into(), basis);
        }
    }
}

/// Fill the fields that say the same for a server or view from before dialogs, from the judge's
/// `dialog`, where the judge left them out. `own`: the dialog is the session's.
pub fn older(v: &mut JudgeVerdict, own: bool) {
    let dialog = &v.brief.dialog.clone();
    if dialog.is_empty() || v.stall == StallKind::Permission {
        return;
    }
    let one = |t: &str| guess::plain(t);
    if v.owner_question.as_deref().is_none_or(str::is_empty) {
        let asks = dialog.iter().filter(|q| q.whose != Whose::NothingAsked);
        let asks: Vec<&str> = asks.map(|q| q.question.as_str()).collect();
        v.owner_question = (!asks.is_empty()).then(|| asks.join(" "));
    }
    let b = &mut v.brief;
    let several = dialog.len() > 1;
    if b.needs.as_deref().is_none_or(str::is_empty) {
        b.needs = Some(match several {
            true => format!("Answer the {} questions", dialog.len()),
            false => dialog[0].question.clone(),
        });
    }
    let plain = !dialog.iter().any(|q| q.multi_select);
    let labels = |q: &DialogQuestion| q.options.iter().map(|o| one(&o.label)).collect::<Vec<_>>();
    if several {
        if plain && b.parts.is_empty() && dialog.iter().all(|q| q.options.len() > 1) {
            let part = |q: &DialogQuestion| BriefPart {
                label: q.header.clone(),
                ask: q.question.clone(),
                options: labels(q),
                pick: q.pick.first().copied(),
                basis: q.rests.clone().filter(|_| !q.pick.is_empty()),
                sign_off: q.sign_off,
                left_out: 0,
            };
            b.parts = dialog.iter().map(part).collect();
        }
        b.recommend_action = Some("none".into());
        let why = dialog.iter().filter(|q| !q.pick.is_empty());
        let why = why.filter_map(|q| Some(format!("{}: {}", q.header, q.why.as_deref()?)));
        let why = why.collect::<Vec<_>>().join(" ");
        b.recommend_why = (!why.is_empty()).then_some(why);
        return;
    }
    let q = &dialog[0];
    if plain && !own && v.suggested_answers.is_empty() {
        v.suggested_answers = labels(q);
    }
    if plain && own && v.verdict == Verdict::Hold {
        v.suggested_answers = labels(q);
    }
    let told = v.verdict == Verdict::Reply;
    let picked = q.pick.first().filter(|_| plain).copied();
    let picked = picked.and_then(|n| q.options.get(n)).map(|o| one(&o.label));
    b.recommend_reply = match told {
        true => v.reply.clone(),
        false => picked,
    };
    b.recommend_action = Some(
        if b.recommend_reply.is_some() {
            "reply"
        } else {
            "none"
        }
        .into(),
    );
    b.recommend_basis = q.rests.clone().filter(|_| b.recommend_reply.is_some());
    b.recommend_why.clone_from(&q.why);
}

/// What the assistant answered or would answer (`reply`) as the pick of its one question: the
/// option in those words, or one more of its own.
pub fn say(dialog: &mut [DialogQuestion], reply: &str, basis: PickBasis) {
    let [q] = dialog else { return };
    let same = |o: &DialogOption| flat(&guess::plain(&o.label)) == flat(reply);
    let at = q.options.iter().position(same);
    let at = at.or_else(|| {
        let fits = q.whose != Whose::Its && reply.chars().count() <= ItemBrief::OPTION_MAX;
        fits.then(|| {
            q.options.push(DialogOption {
                label: reply.to_owned(),
                ..DialogOption::default()
            });
            q.options.len() - 1
        })
    });
    q.pick = at.into_iter().collect();
    q.basis = at.map(|_| basis);
}

/// The option that has the session asked for what a job's steps are, on the question that asks
/// whether it is done. It is the assistant's pick: nobody can do what isn't said.
pub fn add_ask(dialog: &mut [DialogQuestion]) {
    let done = |q: &DialogQuestion| q.options.iter().any(|o| o.means == Some(OptionMeans::Done));
    let at = dialog.iter().position(done).unwrap_or_default();
    let Some(q) = dialog.get_mut(at).filter(|q| !q.multi_select) else {
        return;
    };
    q.options.push(DialogOption {
        label: "Ask it first: what exactly to do, step by step?".into(),
        description: Some("I send that; this stays here until it answers.".into()),
        means: Some(OptionMeans::Ask),
    });
    q.pick = vec![q.options.len() - 1];
    q.basis = None;
    q.why = Some("Nobody can do this from what it wrote.".into());
}

/// Whether `message` says `fact` already: four of five of its words, in their order and close
/// together.
pub fn says(message: &str, fact: &str) -> bool {
    let words = |t: &str| -> Vec<String> {
        let all = guess::words_at(t).into_iter();
        all.map(|(_, w)| w).collect()
    };
    let (there, fact) = (words(message), words(fact));
    let begins = |w: &String| fact.iter().take(2).any(|f| f == w);
    let starts = there.iter().enumerate().filter(|(_, w)| begins(w));
    !fact.is_empty()
        && starts.map(|(n, _)| n).any(|n| {
            let (mut at, mut found) = (n, 0);
            for w in &fact {
                if let Some(k) = there[at..].iter().take(8).position(|t| t == w) {
                    (at, found) = (at + k + 1, found + 1);
                }
            }
            found * 5 >= fact.len() * 4
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(labels: &[&str]) -> Vec<DialogOption> {
        let of = |l: &&str| DialogOption {
            label: (*l).into(),
            ..DialogOption::default()
        };
        labels.iter().map(of).collect()
    }

    fn q(question: &str, labels: &[&str], pick: &[usize], rests: &str) -> DialogQuestion {
        DialogQuestion {
            header: "H".into(),
            question: question.into(),
            whose: Whose::MyOptions,
            options: opts(labels),
            pick: pick.to_vec(),
            rests: Some(rests.into()),
            why: Some("As before.".into()),
            sign_off: Some(false),
            ..DialogQuestion::default()
        }
    }

    const FINE: About<'static> = About {
        ask_type: AskType::None,
        stall: StallKind::Question,
        reversible: true,
        cited: false,
        look: false,
        job: false,
        around: &[],
    };

    /// What is left of `q` for an item that is `of`.
    fn left(q: DialogQuestion, of: About) -> DialogQuestion {
        let mut all = [q];
        screen(&mut all, &of);
        let [q] = all;
        assert_eq!((&q.rests, q.sign_off), (&None, None), "never for a view");
        assert_eq!(q.basis.is_some(), !q.pick.is_empty());
        q
    }

    #[test]
    fn a_pick_stands_on_what_it_rests_on() {
        let colour = |rests| {
            q(
                "Which colour for the badge?",
                &["Red", "Green"],
                &[1],
                rests,
            )
        };
        let merge = |rests| q("Merge #44?", &["Merge it", "Not yet"], &[0], rests);
        let drop = |rests| {
            q(
                "Delete the old table?",
                &["Yes, delete it", "Keep it"],
                &[0],
                rests,
            )
        };
        let cited = About {
            cited: true,
            ..FINE
        };
        for (q, of, basis, lasting) in [
            (colour("rule"), FINE, Some(PickBasis::Rule), false),
            (colour("habit"), FINE, Some(PickBasis::Answer), false),
            (colour("guess"), FINE, Some(PickBasis::Guess), false),
            // What the session prefers is nothing of the owner's.
            (colour("session"), FINE, None, false),
            (merge("rule"), FINE, Some(PickBasis::Rule), true),
            (merge("habit"), FINE, Some(PickBasis::Answer), true),
            (merge("guess"), FINE, None, true),
            (drop("rule"), FINE, Some(PickBasis::Rule), true),
            (drop("precedent"), cited, Some(PickBasis::Answer), true),
            // Pointed at nothing, or only a like question.
            (drop("precedent"), FINE, None, true),
            (drop("habit"), FINE, None, true),
            (drop("guess"), FINE, None, true),
        ] {
            let said = format!("{} {:?}", q.question, q.rests);
            let q = left(q, of);
            assert_eq!((q.basis, q.lasting), (basis, lasting), "{said}");
            assert!(q.why.is_some(), "{said}: it says why");
        }
        // The judge alone says that it lasts.
        let mut quiet = colour("guess");
        quiet.lasting = true;
        let quiet = left(quiet, FINE);
        assert!(quiet.lasting && quiet.pick.is_empty());
        let once = About {
            reversible: false,
            ..FINE
        };
        assert!(left(colour("rule"), once).lasting);
    }

    #[test]
    fn a_pick_that_is_no_option_is_dropped_with_its_reason() {
        let labels = ["Gift wrap", "Gift note", "Engraving"];
        let mut any = q("Which extras?", &labels, &[2, 0, 7, 0], "guess");
        any.multi_select = true;
        assert_eq!(left(any, FINE).pick, [0, 2]);
        for pick in [&[7][..], &[0, 1]] {
            let q = left(q("Which extra?", &labels, pick, "guess"), FINE);
            assert_eq!((q.pick.len(), q.why), (0, None));
        }
        let mut marked = q("Which?", &["Red", "Green (Recommended)"], &[1], "session");
        marked = left(marked, FINE);
        let why = marked.why.unwrap();
        assert_eq!(why, "It recommends 2; I have nothing of yours on this.");
    }

    #[test]
    fn nothing_is_signed_off_unseen() {
        let fine = || {
            q(
                "Are you happy with the layouts?",
                &["Yes", "Change them"],
                &[0],
                "guess",
            )
        };
        let look = About { look: true, ..FINE };
        let no = left(fine(), look);
        assert!(no.pick.is_empty());
        assert_eq!(
            no.why.unwrap(),
            "A sign-off is yours, once you have seen it."
        );
        // A colour asked beside it has its guess, which a view holds back until they looked.
        let colour = q("Which colour?", &["Red", "Green"], &[1], "guess");
        assert_eq!(left(colour, look).pick, [1]);
        let mut signs = fine();
        signs.sign_off = Some(true);
        assert!(left(signs, FINE).pick.is_empty());
    }

    #[test]
    fn a_job_is_never_said_to_be_done() {
        let labels = ["Done, the form is updated", "Later", "Wait until I say so"];
        let of = About {
            job: true,
            ask_type: AskType::Physical,
            ..FINE
        };
        for rests in ["rule", "guess"] {
            let q = left(q("Where does the form stand?", &labels, &[0], rests), of);
            let means: Vec<_> = q.options.iter().map(|o| o.means).collect();
            use OptionMeans::{Done, Later};
            assert_eq!(means, [Some(Done), Some(Later), Some(Later)]);
            assert_eq!(
                (q.pick.len(), q.why.as_deref()),
                (0, Some("This is yours to do."))
            );
        }
        // Nothing says how: asking it is the pick.
        let mut all = [q("Where does the form stand?", &labels, &[], "")];
        screen(&mut all, &of);
        add_ask(&mut all);
        let asks = &all[0].options[3];
        assert_eq!(
            (all[0].pick.as_slice(), asks.means),
            (&[3][..], Some(OptionMeans::Ask))
        );
        assert_eq!(all[0].basis, None);
    }

    #[test]
    fn only_words_that_stand_there_are_the_sessions() {
        let message = "The empty page can open with:\n\n- **A)** the last five searches: kept\n\
                       - B) the best sellers\n\nWhich of these should it open with?";
        let list = ["A) the last five searches", "B) the best sellers"];
        let of = |question: &str, labels: &[&str], whose| {
            let q = DialogQuestion {
                whose,
                ..q(question, labels, &[1], "guess")
            };
            of_text(vec![q], message).remove(0)
        };
        let its = "Which of these should it open with?";
        use Whose::*;
        for (question, labels, said, whose) in [
            (its, &list[..], ItsList, ItsList),
            (its, &["Searches", "Best sellers"], ItsList, MyOptions),
            (its, &["Searches", "Best sellers"], MyOptions, MyOptions),
            ("What should it show?", &list, ItsList, MyWording),
            ("What should it show?", &list, Its, MyWording),
            // It says so and copied the sentence all the same.
            (its, &list, MyWording, MyOptions),
            ("Show the best sellers?", &list, NothingAsked, NothingAsked),
        ] {
            assert_eq!(
                of(question, labels, said).whose,
                whose,
                "{question} {said:?}"
            );
        }
        // Its options can be sent as they are; the pick follows its option.
        let long = "x".repeat(200);
        let q = of(
            its,
            &[&long, "Best sellers (Recommended)", "best sellers"],
            MyOptions,
        );
        let labels: Vec<&str> = q.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!((labels, q.pick), (vec!["Best sellers"], vec![0]));
    }

    #[test]
    fn the_sessions_dialog_is_passed_through_word_for_word() {
        let asked = [Question {
            question: "Which **colour**?  ".into(),
            header: Some("Colour".into()),
            multi_select: false,
            options: vec![
                pooltime_plugin::QuestionOption {
                    label: "Red (Recommended)".into(),
                    description: Some("As the price.\n\nAnd the logo.".into()),
                    preview: None,
                },
                Default::default(),
            ],
        }];
        let judged = DialogQuestion {
            header: "Other".into(),
            ..q("Which red?", &["Blue"], &[0], "rule")
        };
        let all = of_session(&asked, std::slice::from_ref(&judged));
        assert_eq!(all[0].question, asked[0].question);
        assert_eq!(
            (all[0].header.as_str(), all[0].whose),
            ("Colour", Whose::Its)
        );
        assert_eq!(all[0].options[0].label, "Red (Recommended)");
        assert_eq!(
            all[0].options[0].description,
            asked[0].options[0].description
        );
        assert_eq!(
            (all[0].pick.as_slice(), all[0].rests.as_deref()),
            (&[0][..], Some("rule"))
        );
        // One entry too many: whose is whose can't be told.
        let none = of_session(&asked, &[judged.clone(), judged]);
        assert_eq!((none[0].pick.len(), none[0].why.as_deref()), (0, None));
    }

    #[test]
    fn a_fact_the_message_says_is_known() {
        let m = "Stacking took 212 orders below cost. All 6 checks on #44 passed, and #47 waits.";
        assert!(says(m, "All 6 checks on #44 passed"));
        assert!(says(m, "The 6 checks on #44 passed"));
        for new in ["PR #47 waits on this answer", "The nightly export runs", ""] {
            assert!(!says(m, new), "{new}");
        }
    }
}
