//! A decision as Claude Code's question dialog ([`ItemBrief::dialog`]): whose words it is in, and
//! which options the assistant may pick. A judge proposes; everything here is decided by code, from
//! what the session itself wrote and from what the pick rests on, and only ever takes away.

use pooltime_plugin::Question;

use super::asking::asking;
use super::claude::peek::HIDDEN;
use super::guess;
use super::proto::{
    cut, one_line, why_kept, AskType, BriefPart, DialogOption, DialogQuestion, ItemBrief,
    JudgeVerdict, OptionMeans, PickBasis, StallKind, Verdict, Whose,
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

/// The mark an item of a list begins with ("A)", "2.", "(b)"), and the rest.
fn marked(item: &str) -> Option<(&str, &str)> {
    let (mark, rest) = item.split_once(' ')?;
    let open = mark.starts_with('(');
    let name = mark.trim_start_matches('(');
    let name = name.strip_suffix(')').or_else(|| match open {
        true => None,
        false => name.strip_suffix('.'),
    })?;
    let one = name.len() == 1 && name.starts_with(|c: char| c.is_ascii_alphabetic());
    let number = !name.is_empty() && name.len() <= 2 && name.bytes().all(|b| b.is_ascii_digit());
    (one || number).then_some((name, rest.trim_start()))
}

/// The lists in `message`, each with its whole items in one line: those with a mark or a bullet of
/// their own lines, and those that one sentence runs through ("A) red, B) green or C) none").
fn lists(message: &str) -> Vec<Vec<String>> {
    let mut all: Vec<Vec<String>> = Vec::new();
    let (mut open, mut blank, mut deep) = (false, false, 0);
    for l in message.lines() {
        let line = l.trim_start();
        let at = l.len() - line.len();
        let bullet = (["- ", "* ", "+ ", "\u{2022} "].iter()).find_map(|b| line.strip_prefix(b));
        let text = flat(bullet.unwrap_or(line));
        if text.is_empty() {
            blank = true;
            continue;
        }
        let item = bullet.is_some() || marked(&text).is_some();
        match all.last_mut() {
            Some(last) if item && open && at <= deep => last.push(text),
            // Of the item above it.
            Some(last) if open && (at > deep || (!item && !blank)) => {
                let one = last.last_mut().expect("a list has an item");
                one.push(' ');
                one.push_str(&text);
            }
            _ if item => {
                (open, deep) = (true, at);
                all.push(vec![text]);
            }
            _ => open = false,
        }
        blank = false;
    }
    for l in message.lines() {
        let l = flat(l);
        let mut items: Vec<String> = Vec::new();
        for w in l.split(' ') {
            let mark = format!("{w} x");
            let name = marked(&mark).map(|(m, _)| m.to_ascii_lowercase());
            let next = match items.len() {
                n if n < 26 => char::from(b'a' + n as u8).to_string(),
                _ => String::new(),
            };
            let number = (items.len() + 1).to_string();
            match name.filter(|m| w.ends_with(')') && (*m == next || *m == number)) {
                Some(_) => items.push(w.to_owned()),
                None => {
                    if let Some(i) = items.last_mut() {
                        i.push(' ');
                        i.push_str(w);
                    }
                }
            }
        }
        for i in &mut items {
            let end = i.strip_suffix(" or").or_else(|| i.strip_suffix(" and"));
            *i = end.unwrap_or(i).to_owned();
        }
        if items.len() > 1 {
            all.push(items);
        }
    }
    all
}

/// Whether the option `label` is what `item` of a list says, whole: "Delete the rows (in the copy)"
/// is another thing than "Delete the rows". It may go on in what is said of the option (`told`).
fn names_item(item: &str, label: &str, told: Option<&str>) -> bool {
    let (item, label) = (flat(item), flat(label));
    let label = label.trim_start_matches("- ");
    let bare = |t| marked(t).map_or(t, |(_, rest)| rest);
    let item = match marked(label) {
        Some(_) => item.as_str(),
        None => bare(&item),
    };
    let Some(rest) = item.strip_prefix(label).filter(|_| !label.is_empty()) else {
        return false;
    };
    let part = |c: char| c.is_alphanumeric() || matches!(c, '\'' | '\u{2019}');
    let between = !rest.starts_with(part);
    let mark = |c: char| !c.is_alphanumeric();
    let rest = rest.trim_matches(mark).to_lowercase();
    let told = flat(told.unwrap_or_default()).to_lowercase();
    let whole = |(at, r): (usize, &str)| {
        !told[..at].ends_with(part) && !told[at + r.len()..].starts_with(part)
    };
    between && (rest.is_empty() || told.match_indices(&rest).any(whole))
}

/// Which of the `words` of `text` is the "in" or "out" of its "fill": right after that, or right after
/// what is filled, where that ends what is said of it ("Fill the form in", not "Fill the box in the
/// shop" or "Fill the bucket and sign in").
fn way_filled(text: &str, words: &[(std::ops::Range<usize>, String)]) -> Option<usize> {
    const NEXT: &[&str] = &[
        "and", "then", "or", "but", "so", "to", "before", "after", "when", "while", "once",
        "until", "if", "as", "now", "please",
    ];
    let fill = words.iter().position(|(_, w)| w == "fill")?;
    let next = |n: usize| NEXT.contains(&words[n].1.as_str());
    let apart = |n: usize| !text[words[n - 1].0.end..words[n].0.start].trim().is_empty();
    let is_way = |n: &usize| matches!(words[*n].1.as_str(), "in" | "out");
    let way = (fill + 1..words.len())
        .take_while(|n| !apart(*n) && !next(*n))
        .find(is_way)?;
    let after = way + 1;
    let ends = after == words.len() || apart(after) || next(after);
    (way == fill + 1 || ends).then_some(way)
}

/// Whether `a` and `b`, the judge's words for the job of one question, are one job told in two ways:
/// "Set the data form", "Fill in the store's data form". In doubt they are two.
pub fn one_job(a: &str, b: &str) -> bool {
    /// What is done to a thing to have it filled in, and words that say nothing of which it is.
    const SAY_NOTHING: &[&str] = &[
        "set", "fill", "update", "complete", "change", "edit", "enter", "put", "finish", "do",
        "to", "of", "for", "at", "the", "a", "an", "this", "that", "these", "those", "your", "my",
        "its", "it", "and", "with", "value", "values", "now", "please", "all",
    ];
    // Which words are left, and whose the thing is.
    let main = |t: &str| {
        let mut words = guess::words_at(t);
        // To fill in and to fill out are one; to sign in and to sign out are not.
        if let Some(way) = way_filled(t, &words) {
            words.remove(way);
        }
        let words = words.into_iter().map(|(_, w)| w);
        let (whose, words): (Vec<String>, Vec<String>) = words.partition(|w| w.ends_with("'s"));
        let left = words
            .into_iter()
            .filter(|w| !SAY_NOTHING.contains(&w.as_str()));
        let one = |w: String| w.strip_suffix('s').map(str::to_owned).unwrap_or(w);
        let mut left: Vec<String> = left.map(one).collect();
        left.sort();
        left.dedup();
        (whose, left)
    };
    let ((whose_a, a), (whose_b, b)) = (main(a), main(b));
    !a.is_empty() && a == b && (whose_a == whose_b || whose_a.is_empty() || whose_b.is_empty())
}

/// Whether `message` has the sentence `text`, whole and word for word: not as a part of one that
/// may say something else ("delete the rows" in "don't delete the rows").
pub fn has_sentence(message: &str, text: &str) -> bool {
    let want = flat(text);
    if want.is_empty() {
        return false;
    }
    let mut all = String::new();
    let mut starts = Vec::new();
    for l in message.lines() {
        let l = l.trim_start();
        let bullet = (["- ", "* ", "+ "].iter()).find_map(|b| l.strip_prefix(b));
        let l = flat(bullet.unwrap_or(l));
        if l.is_empty() {
            continue;
        }
        if !all.is_empty() {
            all.push(' ');
        }
        starts.push(all.len());
        if let Some((_, rest)) = marked(&l) {
            starts.push(all.len() + l.len() - rest.len());
        }
        all.push_str(&l);
    }
    all.match_indices(&want).any(|(at, _)| {
        let before = all[..at].trim_end();
        let begins = starts.contains(&at)
            || before.ends_with([
                '.', '!', '?', ':', '(', '"', '\u{201C}', '\u{2013}', '\u{2014}',
            ]);
        let end = at + want.len();
        let after = &all[end..];
        let ends = want.ends_with(['.', '!', '?', ':'])
            || after.is_empty()
            || after.starts_with(['.', '!', '?', ':'])
            || starts.contains(&(end + 1));
        begins && ends
    })
}

/// The dialog the judge made of what the session wrote (`message`). The words are the session's
/// where they stand there, whatever the judge says; its options are cut down to what can be sent.
pub fn of_text(judged: Vec<DialogQuestion>, message: &str) -> Vec<DialogQuestion> {
    // Also as it was made to be shown: this runs where the session is, and on the server again.
    let there = [message.to_owned(), guess::no_home_paths(message)];
    let lists: Vec<Vec<String>> = there.iter().flat_map(|m| lists(m)).collect();
    let stands = |t: &str| there.iter().any(|m| has_sentence(m, t));
    // All of a list, in its order.
    let listed = |options: &[DialogOption]| {
        let is = |l: &&Vec<String>| {
            let mut both = l.iter().zip(options);
            l.len() == options.len()
                && both.all(|(i, o)| names_item(i, &o.label, o.description.as_deref()))
        };
        !options.is_empty() && lists.iter().any(|l| is(&l))
    };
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
            Whose::Its | Whose::ItsList if its && listed(&options) => Whose::ItsList,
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

/// The judge says of a question in `dialog` that the session asks nothing: not where the sentence
/// stands in its `message`, nor of a `job`, which it wants done. Only what a view is told: whether
/// something is sent goes by the judge's own word.
pub fn asked_after_all(dialog: &mut [DialogQuestion], message: &str, job: bool) {
    let there = [message.to_owned(), guess::no_home_paths(message)];
    let none = |q: &&mut DialogQuestion| q.whose == Whose::NothingAsked;
    for q in dialog.iter_mut().filter(none) {
        if there.iter().any(|m| has_sentence(m, &q.question)) {
            q.whose = Whose::MyOptions;
        } else if job {
            q.whose = Whose::MyWording;
        }
    }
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
    /// The judge says that the answer can be undone, and code found the owner's words it points at.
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
    // Something here can't be undone, and the judge says of none which it is.
    let unsaid = one || !dialog.iter().any(|q| q.lasting);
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
        let does: Vec<&str> = (q.options.iter())
            .map(|o| o.description.as_deref().unwrap_or_default())
            .collect();
        let answers: Vec<&str> = labels.iter().chain(&does).copied().collect();
        let texts = asked.iter().chain(&answers);
        let named = texts.copied().find_map(guess::lasting);
        // What bars a pick is read in all of it; what is said of it, only where it is asked: what
        // leads up to the question may name an act that no answer does.
        let ask = tells_what(&q.question);
        let bare = guess::bare_ask(&asking(&q.question).ask);
        let asks = [ask.as_str(), q.header.as_str()];
        let told = asks.iter().chain(&answers);
        let told = told.copied().find_map(guess::lasting);
        let for_good = q.lasting || (unsaid && (!of.reversible || grave));
        q.lasting = named.is_some() || for_good;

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
        // Whether it may not stand, and why: nothing where that would not be true.
        let mut no: Option<Option<String>> = None;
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
            // What it does, as the option itself says it.
            let does = q
                .pick
                .iter()
                .map(|n| does[*n])
                .collect::<Vec<_>>()
                .join(" ");
            let b = guess::Asked {
                asked: &[],
                reply: &does,
                around: &[],
                direction,
                for_good: false,
            };
            let true_of = guess::Asked {
                asked: &asks,
                around: if bare { &around } else { &answers },
                ..a
            };
            let named_why = || guess::barred(&true_of).or_else(|| guess::barred(&b));
            let ruled = match rests.as_deref() {
                Some("rule") => true,
                Some("precedent") => of.cited,
                _ => false,
            };
            let theirs = ItemBrief::grounded(rests.as_deref());
            if theirs {
                let needs = guess::needs_a_rule(&a, signs == Some(true));
                // Words of theirs that only the judge says there are.
                let claimed = rests.as_deref() == Some("precedent") && q.lasting;
                let mut texts = asked.iter().copied().chain([reply.as_str()]);
                let more = guess::lasts_beside_a_merge(&does)
                    || (!guess::only_merges(&reply) && texts.any(guess::lasts_beside_a_merge));
                if !ruled && (needs || claimed || more) {
                    let for_good = || for_good.then(|| "this can't be undone.".into());
                    no = Some(named_why().or_else(for_good));
                }
            } else if rests.as_deref() == Some("session") {
                no = Some(Some(recommends(q)));
            } else {
                // For good with no act named: the judge's word is enough to bar a guess. An act in
                // another option is, too: the harmless one is no guess beside it.
                let mine = asks.iter().copied().chain([reply.as_str(), does.as_str()]);
                let mine = mine.into_iter().find_map(guess::lasting);
                let lasts = || match (mine, told) {
                    (Some(word), _) => Some(guess::why_lasting(word)),
                    _ if for_good => Some("this can't be undone.".to_owned()),
                    (None, Some(_)) => Some("another answer here can't be undone.".to_owned()),
                    (None, None) => None,
                };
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
                let kind = kind.map(str::to_owned);
                let why = kind.or_else(named_why).or_else(lasts).or_else(look);
                let bars = guess::barred(&a).is_some() || named.is_some();
                no = (why.is_some() || bars).then_some(why);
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
                // With no true reason of its own, the judge's stays.
                q.why = no.map(|no| capital(&no)).or(q.why.take());
            } else if had && of.stall != StallKind::Permission {
                // What it says argues for a pick that is no option.
                q.why = None;
            }
        }
    }
}

/// The part of `question` that says what is asked: the sentence that asks, or all of it where that says
/// nothing by itself ("... Shall I go ahead?").
pub(crate) fn tells_what(question: &str) -> String {
    let ask = asking(question).ask;
    match guess::bare_ask(&ask) {
        true => question.to_owned(),
        false => ask,
    }
}

/// Whether an act that can't be undone is named in what leads up to the question `q`, and neither
/// where it is asked nor in an answer.
pub(crate) fn named_on_the_way(q: &DialogQuestion) -> bool {
    let lasts = |t: &str| guess::lasting(t).is_some();
    let does = |o: &DialogOption| lasts(&o.label) || o.description.as_deref().is_some_and(lasts);
    lasts(&q.question)
        && !lasts(&tells_what(&q.question))
        && !lasts(&q.header)
        && !q.options.iter().any(does)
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

/// Whether the answer `text` is the option `label`, whatever mark that has in its list.
pub fn is_option(label: &str, text: &str) -> bool {
    let plain = |t: &str| flat(&guess::plain(t)).to_lowercase();
    let end = |t: &str| t.trim_end_matches(['.', '!']).to_owned();
    let (label, text) = (end(&plain(label)), end(&plain(text)));
    let bare = marked(&label).map(|(_, rest)| rest);
    !text.is_empty() && (label == text || bare == Some(text.as_str()))
}

/// Whether `text` only puts a job off, and says nothing else that its session should know.
pub fn only_later(text: &str) -> bool {
    const BARE: &[&str] = &[
        "later",
        "not now",
        "not yet",
        "wait",
        "i'll do it",
        "i'll do it later",
        "remind me",
        "remind me later",
    ];
    let said = flat(text).to_lowercase();
    BARE.contains(&said.trim_end_matches(['.', '!']))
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
            let on = basis(b.recommend_basis.as_deref());
            // It read no descriptions. What argues for that guess goes with it, but where only
            // what leads up to the question names an act.
            if q.lasting && on == PickBasis::Guess {
                q.why = match named_on_the_way(q) {
                    true => b.recommend_why.clone(),
                    false => Some("This can't be undone.".into()),
                };
                return;
            }
            (q.pick, q.basis) = (vec![n], Some(on));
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
            let on = basis(p.basis.as_deref());
            if !(q.lasting && on == PickBasis::Guess) {
                (q.pick, q.basis) = (vec![n], Some(on));
            }
        }
    }
}

/// Take from the fields that say the same for a view from before dialogs what the dialog of `b` has
/// no pick for since it lasts, with what argued for it.
pub fn agree(b: &mut ItemBrief) {
    let dropped = |q: &DialogQuestion| q.lasting && q.pick.is_empty();
    if let [q] = b.dialog.as_slice() {
        let action = b.recommend_action.as_deref();
        if dropped(q) && matches!(action, Some("reply" | ItemBrief::GUESS)) {
            b.recommend_action = Some("none".into());
            (b.recommend_reply, b.recommend_basis) = (None, None);
            b.recommend_why = match named_on_the_way(q) {
                true => q.why.clone(),
                false => Some("this can't be undone.".into()),
            };
        }
        return;
    }
    if b.dialog.len() != b.parts.len() {
        return;
    }
    let mut any = false;
    for (q, p) in b.dialog.iter().zip(&mut b.parts) {
        if dropped(q) && p.pick.is_some() {
            (p.pick, p.basis, any) = (None, None, true);
        }
    }
    if any {
        let why = b.recommend_why.take().map(|w| why_kept(&b.parts, &w));
        b.recommend_why = why.filter(|w| !w.is_empty());
    }
}

/// The session opened a dialog of its own (`b.dialog`) about what it asked in its text: what older
/// views read suggests nothing that was only picked there.
pub fn reopened(b: &mut ItemBrief) {
    agree(b);
    let picked = match b.dialog.as_slice() {
        [q] if !q.multi_select => q.pick.first().and_then(|n| q.options.get(*n)),
        _ => None,
    };
    let picked = picked.map(|o| guess::plain(&o.label));
    if matches!(
        b.recommend_action.as_deref(),
        Some("reply" | ItemBrief::GUESS)
    ) {
        if picked.is_none() {
            b.recommend_action = Some("none".into());
            (b.recommend_basis, b.recommend_why) = (None, None);
        }
        b.recommend_reply = picked;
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
    if dialog.is_empty() || (v.stall == StallKind::Permission && !own) {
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
/// option in those words, or one more of its own: the list is then no longer the session's.
pub fn say(dialog: &mut [DialogQuestion], reply: &str, basis: PickBasis) {
    let [q] = dialog else { return };
    let at = q.options.iter().position(|o| is_option(&o.label, reply));
    let at = at.or_else(|| {
        let fits = q.whose != Whose::Its && reply.chars().count() <= ItemBrief::OPTION_MAX;
        fits.then(|| {
            q.options.push(DialogOption {
                label: reply.to_owned(),
                ..DialogOption::default()
            });
            if q.whose == Whose::ItsList {
                q.whose = Whose::MyOptions;
            }
            q.options.len() - 1
        })
    });
    q.pick = at.into_iter().collect();
    q.basis = at.map(|_| basis);
}

/// The option that has the session asked for what a job's steps are, on the question that asks
/// whether it is done. `pick`: nobody knows of a place that may have them, so it is the assistant's
/// pick, too.
pub fn add_ask(dialog: &mut [DialogQuestion], pick: bool) {
    let done = |q: &DialogQuestion| q.options.iter().any(|o| o.means == Some(OptionMeans::Done));
    let at = dialog.iter().position(done);
    let q = at.and_then(|n| dialog.get_mut(n));
    let Some(q) = q.filter(|q| !q.multi_select) else {
        return;
    };
    q.options.push(DialogOption {
        label: "Ask it first: what exactly to do, step by step?".into(),
        description: Some("I send that; this stays here until it answers.".into()),
        means: Some(OptionMeans::Ask),
    });
    if pick {
        q.pick = vec![q.options.len() - 1];
        q.basis = None;
        q.why = Some("I found no steps for this.".into());
    }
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
            (merge("precedent"), cited, Some(PickBasis::Answer), true),
            (merge("precedent"), FINE, None, true),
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

    /// What an option does stands in its description as often as in its label.
    #[test]
    fn descriptions_are_read_for_what_lasts() {
        let go = |rests: &str, does: &str| {
            let mut q = q("Go on with it?", &["Yes, go ahead", "Not yet"], &[0], rests);
            q.options[0].description = Some(does.into());
            q
        };
        let gone = "Merges #44 and deletes the old table.";
        for rests in ["guess", "habit", "precedent"] {
            let q = left(go(rests, gone), FINE);
            assert!(q.lasting && q.pick.is_empty(), "{rests}");
        }
        assert_eq!(left(go("rule", gone), FINE).pick, [0]);
        // A merge by itself, as they said yes to one before.
        let q = left(go("habit", "Merges #44."), FINE);
        assert_eq!((q.lasting, q.pick.as_slice()), (true, &[0][..]));
        let q = left(go("guess", "It goes on with the badge."), FINE);
        assert_eq!((q.lasting, q.pick.as_slice()), (false, &[0][..]));
        // Of the other option: it lasts, and nothing is said for this one by a guess.
        for rests in ["guess", "rule"] {
            let mut other = go(rests, "It goes on with the badge.");
            other.options[1].description = Some("Deletes the branch.".into());
            let q = left(other, FINE);
            assert!(q.lasting);
            assert_eq!(q.pick.is_empty(), rests == "guess");
            assert!(q.why.is_some());
        }
    }

    /// An act that only what leads up to the question names still bars a guess; but why is never
    /// that the answer does it.
    #[test]
    fn an_act_told_on_the_way_to_the_question_is_no_reason() {
        let before = "Background: the spring sale needs three small changes, and only one can go \
                      first. All three are drafts: nothing is wired in, tested or deployed, and \
                      the old banner was deleted last week. Each one stands by itself.";
        let long = |rests: &str, ask: &str| {
            q(
                &format!("{before} {ask}"),
                &["The banner", "The size guide"],
                &[0],
                rests,
            )
        };
        for rests in ["guess", "habit"] {
            let q = left(long(rests, "Which one goes first?"), FINE);
            assert!(q.lasting && q.pick.is_empty(), "{rests}: barred as before");
            assert_eq!(q.why.as_deref(), Some("As before."), "{rests}");
        }
        // The question itself, or an option, names it.
        let named = left(long("guess", "Which one should I deploy first?"), FINE);
        assert_eq!(
            named.why.as_deref(),
            Some("This deploys, and that can't be undone.")
        );
        let mut other = long("guess", "Which one goes first?");
        other.options[1].description = Some("Deletes the old table.".into());
        assert_eq!(
            left(other, FINE).why.as_deref(),
            Some("Another answer here can't be undone.")
        );
        // One that says nothing by itself is about what is said before it.
        let gone = "This deletes the old table. It has not been read since March, and everything \
                    in it is in the new one too, as I checked twice with both of the scripts.";
        for ask in [
            "Shall I go ahead?",
            "Is that okay?",
            "Do you want me to go on?",
        ] {
            let q = q(&format!("{gone} {ask}"), &["Yes", "No"], &[0], "guess");
            let q = left(q, FINE);
            assert!(q.pick.is_empty());
            assert_eq!(
                q.why.as_deref(),
                Some("This deletes data, and that can't be undone."),
                "{ask}"
            );
        }
        // Or what is said around it, where nothing stands before.
        for (question, why) in [
            (
                "Shall I go ahead?",
                "This deletes data, and that can't be undone.",
            ),
            ("Do the new badges look right?", "As before."),
        ] {
            let of = About {
                around: &["This deletes the old table."],
                ..FINE
            };
            let q = left(q(question, &["Yes", "No"], &[0], "guess"), of);
            assert!(q.pick.is_empty());
            assert_eq!(q.why.as_deref(), Some(why), "{question}");
        }
        // The judge says so itself.
        let mut said = long("guess", "Which one goes first?");
        said.lasting = true;
        assert_eq!(
            left(said, FINE).why.as_deref(),
            Some("This can't be undone.")
        );
        // What says the same for an older view, or came from an older judge.
        let mut b = ItemBrief {
            recommend_action: Some("reply".into()),
            recommend_reply: Some("The banner".into()),
            recommend_basis: Some("guess".into()),
            recommend_why: Some("It is seen by all.".into()),
            ..ItemBrief::default()
        };
        let mut old = [long("guess", "Which one goes first?")];
        (old[0].pick, old[0].why, old[0].lasting) = (Vec::new(), None, true);
        carry(&mut old, &b);
        assert!(old[0].pick.is_empty());
        assert_eq!(old[0].why.as_deref(), Some("It is seen by all."));
        b.dialog = vec![left(long("guess", "Which one goes first?"), FINE)];
        agree(&mut b);
        assert_eq!(
            (b.recommend_reply, b.recommend_why.as_deref()),
            (None, Some("As before."))
        );
    }

    /// Whatever the judge says of it: an act in ordinary words lasts, in an option or in what is
    /// said of one, in any form and with words between.
    #[test]
    fn an_act_in_ordinary_words_lasts() {
        const ACTS: &[&str] = &[
            "Drop the old table",
            "Drops the old table.",
            "Makes the repository public.",
            "Charges the card on file.",
            "Truncates the orders table",
            "Squashes the branch into main",
            "Closes the account",
            "Close out the old customer's account",
            "Empties the bucket",
            "Emptying the shop's old bucket",
            "Posts it to the public channel",
            "Discards what is there",
            "Shuts the old server down",
            "Terminates the machine",
            "Clears all of the orders",
            "Transfers the domain",
            "Notifies all users",
            "Rewrites the history",
            "Cleans up the old branches",
            "Renews the plan",
            "Sign the contract",
            "Overwrites it",
        ];
        for act in ACTS {
            let mut told = q(
                "Go on with it?",
                &["Yes, go ahead", "Not yet"],
                &[0],
                "guess",
            );
            told.options[0].description = Some((*act).into());
            let label = q("What next?", &[act, "Not yet"], &[0], "guess");
            let asked = q(&format!("{act}?"), &["Yes", "Not yet"], &[0], "guess");
            for (at, one) in [("told", told), ("label", label), ("asked", asked)] {
                let one = left(one, FINE);
                assert!(one.lasting && one.pick.is_empty(), "{act}, {at}");
                assert!(one.why.is_some(), "{act}, {at}");
            }
        }
        for fine in [
            "Shows the order in a row",
            "Closes the panel when they tap beside it",
            "An empty page with a picture",
            "Uses the wide layout",
            "Starts with the badge",
        ] {
            let mut one = q(
                "Go on with it?",
                &["Yes, go ahead", "Not yet"],
                &[0],
                "guess",
            );
            one.options[0].description = Some(fine.into());
            let one = left(one, FINE);
            assert!(!one.lasting && one.pick == [0], "{fine}");
        }
    }

    #[test]
    fn a_job_is_known_by_its_main_words() {
        let form = "Set the data form";
        for same in [
            "Fill in the data form",
            "Update the store's data form",
            "Set the data forms",
            "Fill out the data form",
            "Fill the data form in",
            "Please fill the data form out now",
        ] {
            assert!(one_job(form, same), "{same}");
        }
        for (a, b) in [
            (form, "Submit the data form"),
            (form, "Fill in the other data form"),
            (form, "Set Retention in the data form"),
            (form, "Set the form"),
            ("Update the store's form", "Update the shop's form"),
            ("Set it", "Update it"),
            ("Sign in on the phone", "Sign out on the phone"),
            (
                "Fill the bucket and sign in",
                "Fill the bucket and sign out",
            ),
            ("Fill the bucket, sign in", "Fill the bucket, sign out"),
            (
                "Fill the bucket then sign in",
                "Fill the bucket then sign out",
            ),
            (
                "Fill in the form and sign in",
                "Fill in the form and sign out",
            ),
            ("Fill the box in the shop", "Fill the box out the shop"),
            ("Turn the light on", "Turn the light off"),
            ("Set the volume up", "Set the volume down"),
        ] {
            assert!(!one_job(a, b), "{a}, {b}");
        }
    }

    /// Neither a guess nor a past answer goes for a word that is only the topic, and nothing untrue
    /// is said of why.
    #[test]
    fn a_topic_bars_no_pick() {
        for (question, does) in [
            ("What colour for the price?", ""),
            (
                "Where does it say so?",
                "Shows an error message under the field",
            ),
        ] {
            for rests in ["guess", "precedent"] {
                let mut q = q(question, &["Red", "Green"], &[1], rests);
                q.options[1].description = Some(does.into());
                let had = q.why.clone();
                let q = left(
                    q,
                    About {
                        cited: rests != "guess",
                        ..FINE
                    },
                );
                assert_eq!(
                    (q.pick.as_slice(), q.lasting),
                    (&[1][..], false),
                    "{question} {rests}"
                );
                assert_eq!(q.why, had);
            }
        }
    }

    #[test]
    fn several_questions_of_what_cant_be_undone_all_last_unless_one_is_named() {
        let colour = |n: &str| q(&format!("Which {n}?"), &["Red", "Green"], &[1], "guess");
        let once = About {
            reversible: false,
            ..FINE
        };
        let mut all = [colour("badge"), colour("banner")];
        screen(&mut all, &once);
        assert!(all.iter().all(|q| q.lasting && q.pick.is_empty()));
        // The judge says which it is.
        let mut all = [colour("badge"), colour("banner")];
        all[0].lasting = true;
        screen(&mut all, &once);
        assert!(all[0].lasting && all[0].pick.is_empty());
        assert!(!all[1].lasting && all[1].pick == [1]);
    }

    #[test]
    fn what_the_assistant_would_say_is_no_option_of_the_sessions() {
        let list = |labels: &[&str]| {
            let mut q = q("Which region?", labels, &[], "");
            q.whose = Whose::ItsList;
            [q]
        };
        let marked = ["A) Region A", "B) Region B"];
        for (labels, reply, at) in [
            (&marked, "Region B", 1),
            (&marked, "B) Region B", 1),
            (&marked, "region b.", 1),
            (&["1. Region A", "2. Region B"], "Region A", 0),
        ] {
            let mut q = list(labels);
            say(&mut q, reply, PickBasis::Answer);
            assert_eq!((q[0].options.len(), &q[0].pick), (2, &vec![at]), "{reply}");
            assert_eq!(q[0].whose, Whose::ItsList);
        }
        let mut q = list(&marked);
        say(&mut q, "Region C, it is closer", PickBasis::Answer);
        assert_eq!((q[0].options.len(), q[0].whose), (3, Whose::MyOptions));
    }

    #[test]
    fn a_list_is_the_sessions_only_whole_and_in_its_order() {
        let of = |message: &str, question: &str, labels: &[&str]| {
            let mut q = q(question, labels, &[], "");
            q.whose = Whose::ItsList;
            of_text(vec![q], message).remove(0).whose
        };
        use Whose::*;
        let regions = "Where should it run?\n\nA) Region A.\nB) **Region B**\n\
                       C) don't delete the rows";
        let asks = "Where should it run?";
        for (labels, whose) in [
            (
                &["A) Region A", "B) Region B", "C) don't delete the rows"][..],
                ItsList,
            ),
            (&["Region A", "Region B", "don't delete the rows"], ItsList),
            (&["Region A", "Region B", "delete the rows"], MyOptions),
            (&["Region A", "Region B", "don't delete"], MyOptions),
            (&["Region A", "Region B"], MyOptions),
            (
                &["Region B", "Region A", "don't delete the rows"],
                MyOptions,
            ),
            (
                &["B) Region A", "A) Region B", "C) don't delete the rows"],
                MyOptions,
            ),
        ] {
            assert_eq!(of(regions, asks, labels), whose, "{labels:?}");
        }
        let line = "Shall it be A) red, B) green or C) none?";
        assert_eq!(of(line, line, &["A) red", "B) green", "C) none"]), ItsList);
        assert_eq!(of(line, line, &["A) red", "C) none"]), MyOptions);
        // One that goes on is not that item, however it does, unless the option says the rest.
        for (item, label) in [
            ("Delete the rows, but only in the copy", "Delete the rows"),
            ("Delete the rows (only in the copy)", "Delete the rows"),
            ("Delete the rows (in the copy)", "Delete the rows"),
            (
                "Delete the rows \u{2014} just the copy's",
                "Delete the rows",
            ),
            ("Delete the rows - just the copy's", "Delete the rows"),
            ("Delete the rows: never", "Delete the rows"),
            ("Delete the rows. But ask first", "Delete the rows"),
            ("keep it or delete it", "keep it"),
        ] {
            let asks = "What about the rows?";
            let message = format!("{asks}\n\n- {item}\n- Wait,");
            assert_eq!(of(&message, asks, &[label, "Wait"]), MyOptions, "{item}");
            let mut q = q(asks, &[label, "Wait"], &[], "");
            q.whose = ItsList;
            let rest = item.strip_prefix(label).unwrap();
            q.options[0].description = Some(rest.trim_start_matches([',', ':', '.', ' ']).into());
            assert_eq!(
                of_text(vec![q], &message).remove(0).whose,
                ItsList,
                "{item}"
            );
        }
        // What is said of it has the rest in whole words.
        for (item, label, told, whose) in [
            ("Keep it (no)", "Keep it", "Not now", MyOptions),
            ("Keep it (no)", "Keep it", "No, it stays", ItsList),
            ("Can't say", "Can", "It won't say", MyOptions),
        ] {
            let asks = "What about the rows?";
            let mut q = q(asks, &[label, "Wait"], &[], "");
            q.whose = ItsList;
            q.options[0].description = Some(told.into());
            let message = format!("{asks}\n\n- {item}\n- Wait");
            assert_eq!(of_text(vec![q], &message).remove(0).whose, whose, "{item}");
        }
        // A question is a whole sentence, not the end of another.
        let not = "I don't delete the rows. Shall I go on? Tell me: is it fine?";
        let yes = &["Yes", "No"][..];
        for (question, whose) in [
            ("delete the rows.", MyWording),
            ("Shall I go", MyWording),
            ("Shall I go on?", MyOptions),
            ("is it fine?", MyOptions),
        ] {
            assert_eq!(of(not, question, yes), whose, "{question}");
        }
    }

    /// A label with a masked part names nothing the session knows.
    #[test]
    fn a_masked_label_is_no_option() {
        let labels = [&format!("Use {HIDDEN}")[..], "Make a new key"];
        let mut all = vec![q("Which key?", &labels, &[1], "guess")];
        all = of_text(all, "Which key?");
        assert_eq!(all[0].options.len(), 1);
        assert_eq!(all[0].options[0].label, "Make a new key");
        assert_eq!(all[0].pick, [0]);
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
        add_ask(&mut all, true);
        assert_eq!(all[0].options.len(), 4);
        let asks = &all[0].options[3];
        assert_eq!(
            (all[0].pick.as_slice(), asks.means),
            (&[3][..], Some(OptionMeans::Ask))
        );
        assert_eq!(all[0].basis, None);
        // Where they may stand somewhere it is one way, and no pick.
        let mut other = [q("Where does the form stand?", &labels, &[], "")];
        screen(&mut other, &of);
        let why = other[0].why.clone();
        add_ask(&mut other, false);
        assert_eq!((other[0].options.len(), other[0].pick.len()), (4, 0));
        assert_eq!(other[0].why, why);
        // Only on the question where an answer says that it is done.
        let colour = || left(q("Which colour?", &["Red", "Green"], &[1], "rule"), FINE);
        let mut all = [colour(), all[0].clone()];
        all[1].options.truncate(3);
        add_ask(&mut all, true);
        assert_eq!(
            (all[0].pick.as_slice(), all[1].pick.as_slice()),
            (&[1][..], &[3][..])
        );
        assert_eq!((all[0].options.len(), all[1].options.len()), (2, 4));
        let mut none = [colour(), colour()];
        add_ask(&mut none, true);
        assert_eq!(none, [colour(), colour()]);
    }

    #[test]
    fn only_words_that_stand_there_are_the_sessions() {
        let message = "The empty page can open with:\n\n- **A)** the last five searches\n\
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
    fn what_a_session_asks_is_never_said_to_be_nothing() {
        let message = "Please run `node --version` and paste it.\n\nWhat is in the way?";
        use Whose::*;
        for (question, said, job, whose) in [
            ("What is in the way?", NothingAsked, false, MyOptions),
            ("Did you run it?", NothingAsked, true, MyWording),
            ("Did you run it?", NothingAsked, false, NothingAsked),
            ("Did you run it?", MyWording, false, MyWording),
            ("What is in the way?", ItsList, true, ItsList),
        ] {
            let mut all = [DialogQuestion {
                whose: said,
                ..q(question, &["Yes"], &[], "guess")
            }];
            asked_after_all(&mut all, message, job);
            assert_eq!(all[0].whose, whose, "{question} {said:?} {job}");
        }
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
