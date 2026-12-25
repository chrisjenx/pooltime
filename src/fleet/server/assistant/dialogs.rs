//! An item's decision as a question dialog ([`ItemBrief::dialog`]): made of what the session asked,
//! as the item has it, and of what the judge wrote, by the rules of [`crate::fleet::decision`].

use pooltime_plugin::{Peek, Question, QuestionOption};

use super::store::AskedOf;
use crate::fleet::decision::{self, About};
use crate::fleet::dialog::DialogAnswer;
use crate::fleet::guess;
use crate::fleet::looks;
use crate::fleet::proto::{
    cut, one_line, AskType, DialogQuestion, FleetSession, ItemBrief, JudgeVerdict, OptionMeans,
    PickBasis, SessionState, SinceAsked, StallKind, Whose,
};

/// The longest line of a session's newest message that is shown.
const NEWEST: usize = 90;

/// What an item's dialog is made of.
pub struct Of<'a> {
    pub stall: StallKind,
    /// What the session asked, as the item keeps it, and the message that asks as it was written.
    pub asked: Option<&'a AskedOf>,
    pub message: &'a str,
    /// The verdict, and its brief as the judge wrote it. None: nothing was read.
    pub judged: Option<(&'a JudgeVerdict, &'a ItemBrief)>,
    /// The same brief as the item gets it.
    pub tidied: Option<&'a ItemBrief>,
}

/// The questions of the session's own dialog as an answer to `asked` names them; none where they
/// are not all there, whole.
fn own(asked: Option<&AskedOf>) -> Vec<Question> {
    let Some(a) = asked.filter(|a| a.more == 0) else {
        return Vec::new();
    };
    let whole = |q: &super::store::AskedQuestion| q.more == 0 && !q.options.iter().any(|o| o.cut);
    if !a.dialog.iter().all(whole) {
        return Vec::new();
    }
    let all = a.dialog.iter().map(|q| Question {
        question: q.question.clone(),
        header: q.header.clone(),
        multi_select: q.multi_select,
        options: (q.options.iter())
            .map(|o| QuestionOption {
                label: o.label.clone(),
                description: o.description.clone(),
                preview: None,
            })
            .collect(),
    });
    all.collect()
}

/// Whether the judge's picks are for these questions: the dialog may have changed since it read.
fn same(own: &[Question], judged: &[DialogQuestion]) -> bool {
    let labels = |q: &Question, j: &DialogQuestion| {
        let (a, b) = (q.options.iter(), j.options.iter());
        a.map(|o| &o.label).eq(b.map(|o| &o.label))
    };
    own.len() == judged.len() && own.iter().zip(judged).all(|(q, j)| labels(q, j))
}

/// The decision, each pick screened. Empty where a view has to make it: a question in the session's
/// text that no judge read, or one from before dialogs, and a permission prompt. (A dialog of the
/// session's that speaks of approving something is filed as such a prompt too, and is passed on.)
pub fn made(of: &Of) -> Vec<DialogQuestion> {
    let own = own(of.asked);
    if of.stall == StallKind::Permission && own.is_empty() {
        return Vec::new();
    }
    let judged = of.judged.map_or(&[][..], |(_, b)| &b.dialog);
    let mut dialog = if own.is_empty() {
        // One that couldn't be passed on whole is no text of the session's.
        let passed = judged.iter().any(|q| q.whose == Whose::Its);
        match passed || of.asked.is_some_and(|a| !a.dialog.is_empty()) {
            true => Vec::new(),
            false => decision::of_text(judged.to_vec(), of.message),
        }
    } else {
        let picks = if same(&own, judged) { judged } else { &[] };
        decision::of_session(&own, picks)
    };
    let v = of.judged.map(|(v, _)| v);
    let mut around: Vec<&str> = Vec::new();
    if let Some((v, b)) = of.judged {
        around.push(&v.reason);
        let said = [&b.summary, &b.needs, &b.recommend_why];
        around.extend(said.into_iter().flatten().map(String::as_str));
        around.extend(b.facts.iter().map(|f| f.text.as_str()));
    }
    let found = |v: &JudgeVerdict| {
        let found = v.precedent.as_deref().unwrap_or_default();
        !found.trim().is_empty()
    };
    let tidied = |is: fn(&ItemBrief) -> bool| of.tidied.is_some_and(is);
    let about = About {
        ask_type: v.map_or(AskType::None, |v| v.ask_type),
        stall: of.stall,
        reversible: v.is_none_or(|v| v.reversible),
        cited: v.is_some_and(found),
        look: tidied(|b| b.look_first.is_some()),
        job: tidied(|b| b.job == Some(true)),
        around: &around,
    };
    decision::screen(&mut dialog, &about);
    if let (true, false, Some(b)) = (judged.is_empty(), own.is_empty(), of.tidied) {
        // From an agent that knows no dialogs: what it said, where that is.
        decision::carry(&mut dialog, b);
    }
    dialog
}

/// What the assistant said, or would say (`sent` or not), on the decision; and how it answered,
/// question by question, where that can be told.
pub fn said(b: &mut ItemBrief, v: &JudgeVerdict, reply: &str, sent: bool) -> Vec<DialogAnswer> {
    let basis = match b.recommend_basis.as_deref() {
        _ if v.rule_cited => PickBasis::Rule,
        Some("rule") => PickBasis::Rule,
        r if ItemBrief::grounded(r) => PickBasis::Answer,
        _ => PickBasis::Guess,
    };
    let several = b.dialog.len() > 1;
    match b.dialog.as_mut_slice() {
        [] => {}
        // Never filled in for them, also where nothing would have stopped it from being said.
        [q] if !sent && q.lasting && basis == PickBasis::Guess => {}
        [q] if q.multi_select && !sent => {}
        [q] => decision::say(std::slice::from_mut(q), reply, basis),
        _ if !sent => {}
        all => {
            // One text went to all of it: which answer that was is not known.
            for q in all {
                (q.pick, q.basis, q.why) = (Vec::new(), None, None);
            }
        }
    }
    match sent && !several {
        true => answers(&b.dialog, reply),
        false => Vec::new(),
    }
}

/// The answer `text` to a dialog of one question.
pub fn answers(dialog: &[DialogQuestion], text: &str) -> Vec<DialogAnswer> {
    let [q] = dialog else { return Vec::new() };
    let is = |label: &str| guess::plain(label) == guess::plain(text);
    let picked = q.options.iter().find(|o| is(&o.label));
    vec![DialogAnswer {
        question: q.question.clone(),
        words: picked.is_none().then(|| text.to_owned()),
        picked: picked.map(|o| o.label.clone()).into_iter().collect(),
        note: None,
    }]
}

/// The dialog the session has opened about what its item asked before (`old`), with the picks that
/// are still among its options.
pub fn opened(asked: Option<&AskedOf>, old: &[DialogQuestion]) -> Vec<DialogQuestion> {
    let own = own(asked);
    let mut dialog = decision::of_session(&own, &[]);
    let about = About {
        ask_type: AskType::None,
        stall: StallKind::Question,
        reversible: true,
        cited: false,
        look: false,
        job: false,
        around: &[],
    };
    decision::screen(&mut dialog, &about);
    if dialog.len() != old.len() {
        return dialog;
    }
    for (q, old) in dialog.iter_mut().zip(old) {
        q.lasting |= old.lasting;
        let place = |n: &usize| {
            let label = guess::plain(&old.options.get(*n)?.label);
            (q.options.iter()).position(|o| guess::plain(&o.label) == label)
        };
        let pick: Option<Vec<usize>> = old.pick.iter().map(place).collect();
        let one = |p: &Vec<usize>| !p.is_empty() && (q.multi_select || p.len() == 1);
        if let Some(pick) = pick.filter(one) {
            (q.pick, q.basis) = (pick, old.basis);
            q.why.clone_from(&old.why);
        }
    }
    dialog
}

/// Whether `text`, the owner's answer to a job's question, says that it is not done yet.
pub fn puts_off(b: &ItemBrief, answers: &[DialogAnswer], text: &str) -> bool {
    if b.job != Some(true) {
        return false;
    }
    let one = |label: &str| {
        let mut all = b.dialog.iter().flat_map(|q| &q.options);
        let o = all.find(|o| guess::plain(&o.label) == guess::plain(label));
        match o {
            Some(o) => o.means,
            None => decision::means(label),
        }
    };
    let said = answers
        .iter()
        .flat_map(|a| a.picked.iter().map(String::as_str).chain(a.words()));
    let said: Vec<_> = match answers.is_empty() {
        true => vec![one(text)],
        false => said.map(one).collect(),
    };
    !said.contains(&Some(OptionMeans::Done)) && said.contains(&Some(OptionMeans::Later))
}

/// What the session wrote after it asked at `at`. None: nothing, or its agent doesn't say when.
pub fn since(s: &FleetSession, peek: &Peek, at: Option<u64>) -> Option<SinceAsked> {
    let at = at?;
    if !super::stall::timed(peek) || super::stall::open_dialog(peek).is_some() {
        return None;
    }
    let after = |t: &Option<u64>| t.is_some_and(|t| t > at);
    let messages = peek.said_ats.iter().filter(|t| after(t)).count();
    let newest = peek.said.last().filter(|_| messages > 0)?;
    let first = first_sentence(newest);
    let all = messages == peek.said.len() && messages >= crate::fleet::claude::peek::MAX_SAID;
    Some(SinceAsked {
        messages: u32::try_from(messages).unwrap_or(u32::MAX),
        // One would have closed the question.
        yours: 0,
        at_least: all,
        newest: (!first.is_empty()).then(|| cut(looks::from_home(&first, &s.info.cwd), NEWEST)),
        stopped_at: (s.info.state == SessionState::Done)
            .then_some(peek.said_at)
            .flatten(),
    })
}

/// The first sentence of `text` that says something, without its markdown.
fn first_sentence(text: &str) -> String {
    let mut lines = text.lines().map(str::trim);
    let line = lines.find(|l| {
        let bare = l.trim_start_matches(['#', '-', '*', '>', '|', '`', ' ']);
        bare.chars().any(char::is_alphanumeric) && !l.starts_with("```")
    });
    let line = line.unwrap_or_default().replace(['*', '`'], "");
    let line = one_line(line.trim_start_matches(['#', '>', '-', ' ']));
    let end = line.match_indices(['.', '!', '?']).find(|(n, _)| {
        let next = line[n + 1..].chars().next();
        next.is_none_or(char::is_whitespace)
    });
    match end {
        Some((n, _)) => line[..=n].to_owned(),
        None => line,
    }
}
