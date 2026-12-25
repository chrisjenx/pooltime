//! What the owner is to do, as the texts that say it have it. A judge quotes lines; code finds each in
//! its source and shows the passage it stands in, as written: the line that leads it in, its heading,
//! its whole list and the sentence after it. Only the quoted lines are steps. What the lines around
//! them mean is the owner's to read: no code decides that "Already done:" makes a list no job.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use super::named::{is_named, names_it, Named};
use crate::fleet::proto::{
    ItemBrief, Place, TodoAlso, TodoLine, TodoMark, TodoPassage, TodoRead, TodoStep,
};
use crate::fleet::sync::sha256_hex;

/// A message of the session since the owner last wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Said {
    pub text: String,
    /// When it was written (Unix ms), where that is known.
    pub at: Option<u64>,
    /// Which one it is to the one that asks.
    pub when: When,
    /// Only its start is here.
    pub cut: bool,
    /// It is an open dialog: its items are the answers to pick from, not steps.
    pub dialog: bool,
    /// It only says again what another one asks: other words, or not there, at the next look.
    pub again: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum When {
    /// It asks.
    #[default]
    Asks,
    Earlier,
    Later,
}

/// How many other messages are named, each by its time.
const OTHERS: usize = 3;

/// What came of the lines a judge quoted.
#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    pub todo: Vec<TodoStep>,
    pub passages: Vec<TodoPassage>,
    pub also: Vec<TodoAlso>,
    /// For the next look at the same question; none without a mark.
    pub read: Option<TodoRead>,
    /// Some were marked by an earlier look.
    pub kept: bool,
}

/// A text the judge was given.
struct Text {
    /// Of the messages 0, else of `named` one before.
    source: usize,
    hash: String,
    blocks: Vec<Block>,
    lines: Vec<Line>,
}

/// A step, with its text's place and its lines in that.
type Found = (usize, Range<usize>, TodoStep);

/// A line to show: a whole block, or a sentence of one.
struct Line {
    block: usize,
    /// Which part of [`Block::body`].
    part: Range<usize>,
}

/// Where a quote stands.
#[derive(Clone)]
struct Hit {
    text: usize,
    lines: Range<usize>,
    /// The line says only that.
    just: bool,
    /// Ticked off, or struck out.
    dropped: bool,
}

impl Text {
    fn new(source: usize, text: &str) -> Text {
        let blocks = blocks(&shown(text));
        let mut lines = Vec::new();
        for (block, b) in blocks.iter().enumerate() {
            let body = b.body();
            let whole = !matches!(b.kind, Kind::Para | Kind::Item)
                || (b.kind == Kind::Item && plain(body).chars().count() <= ItemBrief::STEP_MAX);
            match b.kind {
                Kind::Rule => {}
                _ if whole => lines.push(Line {
                    block,
                    part: 0..body.len(),
                }),
                _ => {
                    let all = sentences(body).into_iter();
                    lines.extend(all.map(|part| Line { block, part }));
                }
            }
        }
        Text {
            source,
            hash: hash(text),
            blocks,
            lines,
        }
    }

    fn hash(&self) -> String {
        self.hash.clone()
    }

    fn step(&self, says: String, named: &[Named]) -> TodoStep {
        let of = self.source.checked_sub(1).map(|n| &named[n]);
        TodoStep {
            text: says,
            from: of.map_or("message", |n| &n.title).to_owned(),
            link: of.map(|n| n.link.clone()),
            ..TodoStep::default()
        }
    }

    /// The lines of the blocks `of`.
    fn of(&self, of: Range<usize>) -> Range<usize> {
        let from = self.lines.partition_point(|l| l.block < of.start);
        from..self.lines.partition_point(|l| l.block < of.end)
    }

    fn body(&self, line: usize) -> &str {
        let l = &self.lines[line];
        &self.blocks[l.block].body()[l.part.clone()]
    }

    fn para(&self, block: Option<usize>) -> Option<usize> {
        block.filter(|b| self.blocks.get(*b).is_some_and(|b| b.kind == Kind::Para))
    }

    /// The lines around the block `n` that are shown with it, and whether each says what is under it.
    fn around(&self, n: usize) -> BTreeMap<usize, bool> {
        let b = &self.blocks;
        let (first, mut last) = list(b, n);
        let single = matches!(b[n].kind, Kind::Para | Kind::Head(_));
        if single && b.get(n + 1).is_some_and(|b| b.listed()) {
            last = list(b, n + 1).1;
        }
        let mut out: BTreeMap<usize, bool> = self.of(first..last + 1).map(|l| (l, false)).collect();
        if let Some(over) = first.checked_sub(1) {
            let all = self.of(over..over + 1);
            // All of one that leads in; of another paragraph above one only the end.
            let lead = !single || b[over].titles() || b[over].leads();
            let end = all.end.saturating_sub(1);
            if b[over].titles() || b[over].kind == Kind::Para {
                let from = if lead { all.start } else { end };
                out.extend((from..all.end).map(|l| (l, lead && l == end)));
            }
        }
        let mut heads = (0..first).rev();
        if let Some(h) = heads.find(|h| b[*h].titles()) {
            for l in self.of(h..h + 1) {
                out.entry(l).or_insert(false);
            }
        }
        if let Some(after) = self.para(Some(last + 1)) {
            out.insert(self.of(after..after + 1).start, false);
        }
        // The item it is in, and the head of its table.
        for i in parents(b, n) {
            out.extend(self.of(i..i + 1).map(|l| (l, true)));
        }
        if let Some(rule) = (first..n).rev().find(|i| b[*i].kind == Kind::Rule) {
            if b[n].kind == Kind::Row {
                let head = (first..rule).filter(|i| b[*i].kind == Kind::Row);
                for i in head {
                    out.extend(self.of(i..i + 1).map(|l| (l, true)));
                }
            }
        }
        out
    }

    /// What `lines` say, as their source has it, with what stands over them where that denies them.
    /// None where that is too long to show, or where the sentence beside them says that they are not
    /// to be done: a step that isn't marked is read in its place, one that is marked may be done.
    fn says(&self, lines: &Range<usize>) -> Option<String> {
        let n = self.lines[lines.start].block;
        let block = &self.blocks[n];
        let said: Vec<String> = lines.clone().map(|l| self.plain(l)).collect();
        let mut said = said.join(" ").trim().to_owned();
        let same = |l: &usize| self.lines[*l].block == n;
        let (first, last) = list(&self.blocks, n);
        let beside = |b: Option<usize>| self.para(b).map(|b| self.of(b..b + 1));
        let before = (lines.start.checked_sub(1).filter(same))
            .or_else(|| beside(first.checked_sub(1))?.last());
        let after = (Some(lines.end).filter(|l| *l < self.lines.len() && same(l)))
            .or_else(|| beside(Some(last + 1))?.next());
        // One with a colon leads something in.
        let near = [before, after].into_iter().flatten();
        let mut near = near.map(|l| self.plain(l)).filter(|s| !s.ends_with(':'));
        if near.any(|s| forbids(&s)) {
            return None;
        }
        // The remark over a line of code.
        let above = self.blocks[..n].iter().rev();
        let mut above = above.take_while(|b| block.code() && b.kind == block.kind);
        if above.find(|b| b.remark()).is_some_and(|b| denies(&b.text)) {
            return None;
        }
        for o in over(&self.blocks, n, first) {
            let o = plain(o.body());
            let mut all: Vec<&str> = sentences(&o).into_iter().map(|r| &o[r]).collect();
            let last = all.pop().unwrap_or_default();
            if all.into_iter().any(forbids) {
                return None;
            }
            if denies(last) {
                said = format!("{}: {said}", last.trim_end_matches([':', '.']));
            }
        }
        (!said.is_empty() && said.chars().count() <= ItemBrief::STEP_MAX).then_some(said)
    }

    fn plain(&self, line: usize) -> String {
        let block = &self.blocks[self.lines[line].block];
        let body = self.body(line);
        match block.kind {
            Kind::Code(_) => seen_only(body).trim().to_owned(),
            Kind::Row => plain(body).trim().trim_matches('|').trim().to_owned(),
            _ => plain(body.strip_prefix("[ ]").unwrap_or(body)),
        }
    }

    /// The line as written.
    fn written(&self, line: usize) -> String {
        let l = &self.lines[line];
        let block = &self.blocks[l.block];
        let whole = l.part == (0..block.body().len());
        let text = if whole { &block.text } else { self.body(line) };
        let text = seen_only(text).trim_end().to_owned();
        // Bold over several sentences.
        match !whole && text.matches("**").count() % 2 == 1 {
            true => text.replace("**", ""),
            false => text,
        }
    }
}

/// The steps a judge quoted from `said`, what the session said, or from `named`, each found in its
/// source, with the passages they stand in, and every other place that may have some; `also`: those
/// that are known already. The same texts and quotes give the same lines, in the order of the texts.
/// What an earlier look marked (`was`) stays while what asks and its sources are the same, whatever is
/// quoted this time: only new steps are added.
pub fn grounded(
    steps: Vec<TodoStep>,
    said: &[Said],
    named: &[Named],
    also: Vec<TodoAlso>,
    was: &[TodoRead],
) -> Steps {
    let mut texts: Vec<Text> = said.iter().map(|s| Text::new(0, &s.text)).collect();
    for (n, named) in named.iter().enumerate() {
        texts.extend(named.texts.iter().map(|t| Text::new(n + 1, t)));
    }
    let source = |from: &str| match from.trim() {
        f if f.eq_ignore_ascii_case("message") => Some(0),
        f => (named.iter().position(|n| n.title.eq_ignore_ascii_case(f))).map(|n| n + 1),
    };
    let mut shown: Vec<BTreeMap<usize, bool>> = texts.iter().map(|_| BTreeMap::new()).collect();
    // Something the judge read there isn't there so.
    let mut missed: HashSet<usize> = HashSet::new();
    // Each line is meant once, by its place: the same words may stand there twice.
    let mut taken: HashSet<(usize, usize)> = HashSet::new();
    let mut found: Vec<Found> = Vec::new();
    // The lines it says are not settled.
    let mut opens: HashSet<(usize, usize)> = HashSet::new();
    let mut last = (0, 0);
    for s in steps {
        let from = source(&s.from);
        let look = |quote: &str| {
            let mut all = find(quote, &texts, from);
            if all.is_empty() && from.is_none() {
                all = find(quote, &texts, None);
            }
            for h in &mut all {
                let line = &texts[h.text].lines[h.lines.start];
                let item = texts[h.text].blocks[line.block].kind == Kind::Item;
                h.dropped |= item && said.get(h.text).is_some_and(|s| s.dialog);
            }
            let fine = all.iter().any(|h| !h.dropped);
            all.retain(|h| !(fine && h.dropped));
            all
        };
        let mut hits = vec![look(&s.text)];
        if hits[0].is_empty() && s.text.contains('\n') {
            hits = s.text.lines().map(look).collect();
            hits.retain(|h| !h.is_empty());
        }
        if hits.iter().all(Vec::is_empty) {
            missed.insert(from.unwrap_or(0));
        }
        for hits in hits {
            let free = |h: &&Hit| h.lines.clone().any(|l| !taken.contains(&(h.text, l)));
            let next = |h: &&Hit| h.text == last.0 && h.lines.start > last.1;
            if let Some(h) = hits
                .first()
                .filter(|_| s.open && !hits.iter().any(|h| free(&h)))
            {
                opens.insert((h.text, h.lines.start));
            }
            let mut all = hits.iter().filter(free);
            let Some(hit) = all.clone().find(next).or_else(|| all.next()).cloned() else {
                continue;
            };
            let text = &texts[hit.text];
            last = (hit.text, hit.lines.start);
            for (l, over) in text.around(text.lines[hit.lines.start].block) {
                *shown[hit.text].entry(l).or_default() |= over;
            }
            let new = |l: &usize| !taken.contains(&(hit.text, *l));
            let from = hit.lines.clone().find(new).unwrap_or(hit.lines.start);
            let to = (from..hit.lines.end).take_while(new).last();
            let lines = from..to.map_or(hit.lines.end, |l| l + 1);
            if s.open {
                opens.insert((hit.text, from));
            }
            taken.extend(lines.clone().map(|l| (hit.text, l)));
            if let Some(says) = text.says(&lines).filter(|_| !hit.dropped) {
                found.push((hit.text, lines, text.step(says, named)));
            }
        }
    }
    let sources = Sources::of(said, named);
    let mut kept = sources.kept(&texts, named, was);
    let keeps = !kept.is_empty();
    let kept_as = kept.iter().map(|(t, l, s)| (*t, l.clone(), s.open));
    let kept_as: Vec<(usize, Range<usize>, bool)> = kept_as.collect();
    for (t, l, _) in &kept {
        for (l, over) in texts[*t].around(texts[*t].lines[l.start].block) {
            *shown[*t].entry(l).or_default() |= over;
        }
    }
    found.sort_by_key(|(t, l, _)| (*t, l.start));
    // The same words elsewhere are new only where they are quoted more often than they are marked.
    let same = |a: &Found, b: &Found| a.0 == b.0 && a.2.text == b.2.text;
    let new: Vec<Found> = (found.iter())
        .filter(|f| {
            let on = |k: &Found| k.0 == f.0 && k.1.start < f.1.end && f.1.start < k.1.end;
            let count = |all: &[Found]| all.iter().filter(|o| same(o, f)).count();
            !kept.iter().any(on) && count(&found) > count(&kept)
        })
        .cloned()
        .collect();
    kept.extend(new);
    let mut found = kept;
    found.truncate(ItemBrief::STEPS);
    found.sort_by_key(|(t, l, _)| (*t, l.start));
    // Right after the last step of each text, whatever it says.
    let mut after: BTreeMap<usize, usize> = BTreeMap::new();
    for (t, l, _) in &found {
        after.insert(*t, l.end);
    }
    after.retain(|t, l| *l < texts[*t].lines.len());
    for (t, l) in &after {
        shown[*t].entry(*l).or_insert(false);
    }

    // One that was marked stays as open as it was.
    for (t, lines, open) in &kept_as {
        for l in lines.clone() {
            opens.remove(&(*t, l));
        }
        if *open {
            opens.insert((*t, lines.start));
        }
    }
    for (t, lines, step) in &mut found {
        step.open = lines.clone().any(|l| opens.contains(&(*t, l)));
    }
    let passages = passages(&texts, &shown, &found, &after, said, named);
    // As its source has it: what is open is cut out after.
    let read = sources.read(&texts, named, &found);
    for (_, _, step) in &mut found {
        let open = step.open;
        cut_out(step, open);
    }

    let mut places = places(&texts, &shown, &missed, said, named);
    places.extend(also.into_iter().map(|a| (None, a)));
    let mut out: Vec<TodoAlso> = Vec::new();
    let mut near: Vec<Option<Near>> = Vec::new();
    for (n, a) in places {
        let same = |o: &&mut TodoAlso| match a.link.is_some() {
            true => o.link == a.link,
            false => o.link.is_none() && o.label == a.label && o.at == a.at,
        };
        match out.iter_mut().zip(&mut near).find(|(o, _)| same(o)) {
            Some((o, was)) => {
                *was = was.or(n);
                let new: Vec<String> = a.why.into_iter().filter(|w| !o.why.contains(w)).collect();
                // It was read, whoever else names it.
                o.why
                    .extend(new.into_iter().filter(|w| w != TodoAlso::SKIPPED));
            }
            None => {
                out.push(a);
                near.push(n);
            }
        }
    }
    let near = near.into_iter().zip(out);
    let near = near.map(|(n, a)| {
        let by_text = || sources.near(&a, &passages, said, named);
        (n.unwrap_or_else(by_text), a)
    });
    let also = in_order(near.collect());
    Steps {
        todo: found.into_iter().map(|(_, _, s)| s).collect(),
        passages,
        also,
        read,
        kept: keeps,
    }
}

/// Tell the value of `step` from what it is for. `open`: it is not settled, and has none yet.
fn cut_out(step: &mut TodoStep, mut open: bool) {
    if let Some((name, said)) = apart(&step.text) {
        step.text = format!("{name}: {said}");
        open |= unsettled(&said);
        match open {
            // That part says what it waits for.
            true => step.note = Some(said),
            false => step.value = Some(said),
        }
    }
    step.open = open;
    if open {
        step.text.insert_str(0, TodoStep::OPEN);
    }
}

/// The name and the value of a step as its source says it, where it is just that: a row of two cells,
/// or a line with a colon. Cut out of the source by code: a judge gives no value. None where the
/// first part denies the rest ("Never run these: ..."), or where what follows the colon is a
/// sentence ("On the phone: open Settings."): that is something to do, not to copy.
fn apart(said: &str) -> Option<(String, String)> {
    let line = |c: &(&str, &str)| !c.1.trim_end().ends_with(['.', '?', '!']);
    let cut = said.split_once(" | ");
    let cut = cut.or_else(|| said.split_once(": ").filter(line));
    let (name, value) = cut.map(|(n, v)| (n.trim(), v.trim()))?;
    let short = !name.is_empty() && name.chars().count() <= 40;
    let named = short && !name.contains(['.', '?', '!']) && !denies(name) && !value.contains(" | ");
    (named && !value.is_empty()).then(|| (name.to_owned(), value.to_owned()))
}

/// Whether the value `said` is none yet, whatever the judge said of it: nobody is to copy that.
fn unsettled(said: &str) -> bool {
    const NOT_YET: &[&str] = &[
        "tbd",
        "to be decided",
        "to be confirmed",
        "to be settled",
        "not decided",
        "not settled",
        "not yet",
        "undecided",
        "unknown",
        "not known",
        "open question",
        "waits for",
        "waiting for",
        "waiting on",
        "depends on",
        "pending",
    ];
    let said = words(said).join(" ");
    said.is_empty() || NOT_YET.iter().any(|w| whole(&said, w))
}

/// Whether every number, name with an `@` and quoted word of `clause`, the judge's own, stands in what
/// it was given: such a value of its own is none.
pub fn knows(clause: &str, own: &str, named: &[Named]) -> bool {
    let texts = named.iter().map(Named::text);
    let texts = std::iter::once(own.to_owned()).chain(texts);
    let texts: Vec<String> = texts.map(|t| plain(&t).to_lowercase()).collect();
    let clause = plain(clause).to_lowercase();
    let there = |v: &str| texts.iter().any(|t| whole(t, v));
    let quoted = clause.split('"').skip(1).step_by(2);
    let words = clause.split_whitespace();
    let words = words.map(|w| w.trim_matches(|c: char| !(c.is_alphanumeric() || c == '#')));
    let values = words.filter(|w| w.contains(|c: char| c.is_ascii_digit() || c == '@'));
    values.chain(quoted).all(|v| v.is_empty() || there(v))
}

/// Where the judge says a job is done, as far as the texts it was given say it, each part of the way
/// there word for word: an address only where it stands there.
pub fn place(p: Option<Place>, own: &str, named: &[Named]) -> Option<Place> {
    let mut p = p?;
    let texts = named.iter().map(Named::text);
    let texts: Vec<String> = std::iter::once(own.to_owned()).chain(texts).collect();
    p.target = p.target.trim().to_owned();
    p.label = plain(&p.label);
    let web = p.target.starts_with("https://") && p.target.is_ascii();
    if !(web && texts.iter().any(|t| whole(t, &p.target))) {
        p.target.clear();
    }
    let flat: Vec<String> = texts.iter().map(|t| plain(t).to_lowercase()).collect();
    let label = plain(&p.label).to_lowercase();
    let parts: Vec<&str> = label.split(['›', '>', '→']).map(str::trim).collect();
    let there = |t: &String| parts.iter().all(|p| !p.is_empty() && whole(t, p));
    flat.iter().any(there).then_some(p)
}

/// Whether `value` stands in `text`, not as a part of a longer word or number.
fn whole(text: &str, value: &str) -> bool {
    let cuts = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    text.match_indices(value).any(|(n, _)| {
        cuts(text[..n].chars().next_back()) && cuts(text[n + value.len()..].chars().next())
    })
}

/// The passages of `texts` that have what is `shown` of them. Where that is too much, the steps and
/// what says what they are stay, and then what is nearest to them.
fn passages(
    texts: &[Text],
    shown: &[BTreeMap<usize, bool>],
    found: &[Found],
    after: &BTreeMap<usize, usize>,
    said: &[Said],
    named: &[Named],
) -> Vec<TodoPassage> {
    let step = |t: usize, l: usize| {
        let of = found.iter().position(|f| f.0 == t && f.1.contains(&l));
        of.map(|n| n as u32)
    };
    let mut all = Vec::new();
    for (t, lines) in shown.iter().enumerate() {
        let near: Vec<usize> = (lines.keys().copied())
            .filter(|l| step(t, *l).is_some())
            .collect();
        for (l, over) in lines {
            let far = near.iter().map(|n| n.abs_diff(*l)).min();
            let rank = match step(t, *l) {
                Some(_) => 0,
                None if *over || after.get(&t) == Some(l) => 1,
                None => 2 + far.unwrap_or(*l),
            };
            all.push((rank, t, *l));
        }
    }
    all.sort_unstable();
    let (mut kept, mut used) = (HashSet::new(), 0);
    for (_, t, l) in all {
        let len = texts[t].written(l).len();
        if kept.len() < ItemBrief::LINES && used + len <= ItemBrief::LINES_MAX {
            used += len;
            kept.insert((t, l));
        }
    }
    let mut out = Vec::new();
    for (t, lines) in shown.iter().enumerate() {
        let (Some(first), Some(last)) = (lines.keys().next(), lines.keys().next_back()) else {
            continue;
        };
        let text = &texts[t];
        let of = last - first + 1;
        let line = |(l, over): (&usize, &bool)| {
            let block = &text.blocks[text.lines[*l].block];
            TodoLine {
                n: (l - first + 1) as u32,
                text: text.written(*l),
                deep: block.deep as u32,
                step: step(t, *l),
                over: *over,
                after: after.get(&t) == Some(l),
                joined: *l > 0 && text.lines[l - 1].block == text.lines[*l].block,
                code: block.code(),
            }
        };
        let of_named = text.source.checked_sub(1).map(|n| &named[n]);
        let other = said.get(t).filter(|s| s.when != When::Asks);
        out.push(TodoPassage {
            from: of_named.map_or("message", |n| &n.title).to_owned(),
            link: of_named.map(|n| n.link.clone()),
            at: other.and_then(|s| s.at),
            of: of as u32,
            rest: (text.lines.len() - of) as u32,
            lines: (lines.iter().filter(|(l, _)| kept.contains(&(t, **l))))
                .map(line)
                .collect(),
        });
    }
    out
}

/// Every place but the passages that may have steps. Whether it does is not told from its words;
/// only of the other messages, of which there are many, those with a list or an instruction.
fn places(
    texts: &[Text],
    shown: &[BTreeMap<usize, bool>],
    missed: &HashSet<usize>,
    said: &[Said],
    named: &[Named],
) -> Vec<(Option<Near>, TodoAlso)> {
    let mut out = Vec::new();
    let its = |s: &Said, why| TodoAlso {
        label: match s.when {
            When::Asks => "its message",
            When::Earlier => "an earlier message",
            When::Later => "a later message",
        }
        .to_owned(),
        at: s.at.filter(|_| s.when != When::Asks),
        why,
        ..TodoAlso::default()
    };
    if missed.contains(&0) {
        let asks = said.first().map(|_| its(&Said::default(), Vec::new()));
        out.extend(asks.map(|a| (Some(Near::Asks), a)));
    }
    let mut others = Vec::new();
    let any = shown.iter().any(|s| !s.is_empty());
    for (n, s) in said.iter().enumerate() {
        let cut = s.cut.then(|| TodoAlso::CUT.to_owned());
        let used = !shown[n].is_empty();
        if s.when == When::Asks {
            // Its steps may be others than those found elsewhere.
            let other = !used && any && lists(&texts[n]);
            if other || cut.is_some() {
                out.push((Some(Near::Asks), its(s, cut.into_iter().collect())));
            }
        } else if if used { s.cut } else { lists(&texts[n]) } {
            let near = if used { Near::Unread } else { Near::Earlier };
            others.push((Some(near), its(s, cut.into_iter().collect())));
        }
    }
    // The newest are first.
    let more = others.len().saturating_sub(OTHERS);
    if more > 1 {
        others.truncate(OTHERS);
        let more = TodoAlso {
            label: format!("{more} more messages"),
            more: more as u32,
            ..TodoAlso::default()
        };
        others.push((Some(Near::Earlier), more));
    }
    out.append(&mut others);
    for (n, named) in named.iter().enumerate() {
        let mut mine = (texts.iter().zip(shown)).filter(|(t, _)| t.source == n + 1);
        let all = |(t, s): (&Text, &BTreeMap<usize, bool>)| s.len() == t.lines.len();
        if missed.contains(&(n + 1)) || !named.why.is_empty() || !mine.all(all) {
            let a = TodoAlso {
                why: named.why.clone(),
                ..place_of(named)
            };
            // The judge read steps there.
            let near = missed.contains(&(n + 1)).then_some(Near::Unread);
            out.push((near, a));
        }
    }
    out
}

/// How near another place is to the question, the nearest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Near {
    /// The message that asks, or what it names.
    Asks,
    /// Shown in part, or named in what is shown.
    Passage,
    /// Not read, or not all, and nothing nearer is known.
    Unread,
    /// Another message with a list.
    Earlier,
    /// Only other messages name it: one of many.
    Counted,
}

/// The places in the order of how near they are. Those that only other messages name are counted.
fn in_order(mut all: Vec<(Near, TodoAlso)>) -> Vec<TodoAlso> {
    all.sort_by_key(|(n, _)| *n);
    let listed = all.partition_point(|(n, _)| *n < Near::Counted);
    let counted = all.len() - listed;
    all.truncate(listed);
    let count = |more: usize, what: &str| TodoAlso {
        label: format!("{more} {what}"),
        other: true,
        more: more as u32,
        ..TodoAlso::default()
    };
    let room = ItemBrief::ALSO - usize::from(counted > 0);
    let more = (listed > room).then(|| listed + 1 - room);
    if more.is_some() {
        all.truncate(room - 1);
    }
    let all = all.into_iter().map(|(n, a)| TodoAlso {
        other: n >= Near::Earlier,
        ..a
    });
    all.chain(more.map(|m| count(m, "more")))
        .chain((counted > 0).then(|| count(counted, "named in its other messages")))
        .collect()
}

fn place_of(named: &Named) -> TodoAlso {
    TodoAlso {
        label: label(&named.title).to_owned(),
        link: Some(named.link.clone()),
        ..TodoAlso::default()
    }
}

/// What asks, and which of the sources it names.
struct Sources<'a> {
    asks: Vec<&'a Said>,
    /// By their place in `named`.
    named: Vec<usize>,
}

impl<'a> Sources<'a> {
    fn of(said: &'a [Said], named: &[Named]) -> Sources<'a> {
        let asks: Vec<&Said> = said.iter().filter(|s| s.when == When::Asks).collect();
        let is = |n: &usize| {
            asks.iter()
                .any(|s| names_it(&s.text, &place_of(&named[*n])))
        };
        let named = (0..named.len()).filter(is).collect();
        Sources { asks, named }
    }

    /// How near `a` is, by which text names it.
    fn near(&self, a: &TodoAlso, passages: &[TodoPassage], said: &[Said], named: &[Named]) -> Near {
        if !is_named(&a.label) {
            return Near::Earlier;
        }
        let shown = |title: &str| passages.iter().any(|p| p.link.is_some() && p.from == title);
        let own = |n: &Named| n.link == *a.link.as_deref().unwrap_or_default();
        let on = |p: &TodoPassage| p.lines.iter().any(|l| names_it(&l.text, a));
        // Of those that name it, whether one is near itself.
        let by = named.iter().enumerate();
        let by = by.filter(|(_, n)| names_it(&n.text(), a));
        let mut by = by.map(|(at, n)| self.named.contains(&at) || shown(&n.title));
        if self.asks.iter().any(|s| names_it(&s.text, a)) {
            Near::Asks
        } else if named.iter().any(|n| own(n) && shown(&n.title)) || passages.iter().any(on) {
            Near::Passage
        } else if said.iter().any(|s| names_it(&s.text, a)) {
            Near::Counted
        } else {
            // Nothing is known of one that no text here names.
            match by.next().is_none_or(|near| near || by.any(|near| near)) {
                true => Near::Unread,
                false => Near::Counted,
            }
        }
    }

    fn hash(&self) -> String {
        let asks = self.asks.iter().filter(|s| !s.again);
        let asks: Vec<_> = asks.map(|s| (&s.text, s.dialog)).collect();
        hash(&format!("{asks:?}"))
    }

    /// The steps that an earlier look marked, where nothing it read is another by now.
    fn kept(&self, texts: &[Text], named: &[Named], was: &[TodoRead]) -> Vec<Found> {
        let asks = self.hash();
        let now = |title: &str| Some(hash_of(named.iter().find(|n| n.title == title)?));
        let same = |r: &&TodoRead| {
            let known = |n: &usize| r.sources.contains_key(&named[*n].title);
            r.asks == asks
                && self.named.iter().all(known)
                && r.sources.iter().all(|(t, h)| now(t).as_ref() == Some(h))
        };
        let Some(was) = was.iter().find(same) else {
            return Vec::new();
        };
        let hashes: Vec<String> = texts.iter().map(Text::hash).collect();
        let mut out: Vec<Found> = Vec::new();
        for m in &was.marks {
            let lines = m.line as usize..m.line.saturating_add(m.lines) as usize;
            // The same message may be there twice.
            let new = |t: &usize| !out.iter().any(|f| f.0 == *t && f.1.start == lines.start);
            let mut all = (0..texts.len()).filter(|t| hashes[*t] == m.text);
            let Some(t) = all.find(new) else { continue };
            if lines.is_empty() || lines.end > texts[t].lines.len() {
                continue;
            }
            let says = texts[t].says(&lines).filter(|s| hash(s) == m.says);
            out.extend(says.map(|s| {
                let step = TodoStep {
                    open: m.open,
                    ..texts[t].step(s, named)
                };
                (t, lines, step)
            }));
        }
        out
    }

    /// What the next look is to know of this one.
    fn read(&self, texts: &[Text], named: &[Named], found: &[Found]) -> Option<TodoRead> {
        let used = found
            .iter()
            .filter_map(|f| texts[f.0].source.checked_sub(1));
        let sources = self.named.iter().copied().chain(used);
        let mark = |(t, l, s): &Found| TodoMark {
            text: texts[*t].hash(),
            line: l.start as u32,
            lines: l.len() as u32,
            says: hash(&s.text),
            open: s.open,
        };
        (!found.is_empty()).then(|| TodoRead {
            asks: self.hash(),
            sources: sources
                .map(|n| (named[n].title.clone(), hash_of(&named[n])))
                .collect(),
            marks: found.iter().map(mark).collect(),
        })
    }
}

/// Enough of a hash to tell texts apart.
fn hash(text: &str) -> String {
    let mut all = sha256_hex(text.as_bytes());
    all.truncate(16);
    all
}

fn hash_of(named: &Named) -> String {
    hash(&format!("{:?}", named.texts))
}

/// `#163` of `issue #163`.
pub fn label(title: &str) -> &str {
    title.strip_prefix("issue ").unwrap_or(title)
}

/// Whether `text` has a list or an instruction.
fn lists(text: &Text) -> bool {
    let reads = |n: usize| {
        let said = text.plain(n);
        for_you(&said) || instructs(&said)
    };
    text.blocks.iter().any(Block::listed) || (0..text.lines.len()).any(reads)
}

/// Whether the sentence `text` reads as something for its reader to do.
fn instructs(text: &str) -> bool {
    const DO: &str = " accept add allow answer approve ask assign attach book buy call cancel change \
        charge check choose clear click close confirm connect copy create delete deny disable \
        disconnect do double download drag edit email enable enter export fill find follow get give go \
        grant hold import insert install invite join keep leave link log look make merge message move \
        open order pair paste pay pick plug point post press publish pull push put reboot register \
        reload remove rename renew reopen replace reply reset restart revoke rotate run save scan \
        select send set share show sign start stop submit switch take tap tell test tick transfer try \
        turn type uncheck uninstall unlink unlock unplug untick update upgrade upload use verify visit \
        wait watch write ";
    const FIRST: &str =
        " after afterwards again also and finally first just last lastly next now once \
        or please second so that then third ";
    // "Pull request #12", "Update: it is done", "Check 3 passed".
    const NOUN: &str = " are has is of passed question questions request requests was ";
    let is = |all: &str, w: &str| all.contains(&format!(" {w} "));
    let opens = |part: &str| {
        // "Post-quantum" is no "post".
        let first = part
            .split_whitespace()
            .find(|w| !is(FIRST, &w.to_lowercase()));
        let words = words(part);
        let mut rest = words.iter().skip_while(|w| is(FIRST, w));
        !first.is_some_and(|w| w.contains('-'))
            && rest.next().is_some_and(|w| is(DO, w))
            && !rest.next().is_some_and(|w| is(NOUN, w))
    };
    // "Tell me when it is done" is an answer to give here.
    let here = |part: &str| {
        let words = words(part);
        let mut rest = words.iter().skip_while(|w| is(FIRST, w));
        rest.next().is_some_and(|w| w == "tell") && rest.next().is_some_and(|w| w == "me")
    };
    // "On the phone: open Settings", "When it asks, press Allow".
    let parts = text.split([':', ',', ';']);
    // "I'll mark it ready, merge it": the writer goes on.
    let own = |p: &&str| words(p).iter().any(|w| w == "i'll" || w == "we'll");
    let mut parts = parts.take_while(|p| !own(p));
    parts.any(|p| opens(p) && !here(p))
}

/// Whether `text` says that something is its reader's to do.
fn for_you(text: &str) -> bool {
    const YOU: &[&str] = &[
        "you need",
        "you'll need",
        "you will need",
        "you also need",
        "you still need",
        "you have to",
        "you'll have to",
        "you'd have to",
        "you must",
        "you should",
        "you can",
        "you could",
        "needs you to",
        "need you to",
        "for you to",
        "please",
        "your turn",
        "your side",
        "from you",
        "yours to",
    ];
    let said = format!(" {} ", words(text).join(" "));
    YOU.iter().any(|y| said.contains(&format!(" {y} ")))
}

/// `text` on one line, without markdown's marks, links' addresses and what is struck out; what it has as code stays as
/// it is, but for the marks around it.
fn plain(text: &str) -> String {
    let text = seen_only(&unstruck(text));
    let parts: Vec<&str> = text.split('`').collect();
    let mut out = String::new();
    let mut address = false;
    for (n, part) in parts.iter().enumerate() {
        // An odd mark is none.
        if n % 2 == 1 && n + 1 < parts.len() {
            if !address {
                out.push_str(part);
            }
            continue;
        }
        let mut rest = *part;
        let mut bare = String::new();
        loop {
            if address {
                let Some(end) = rest.find(')') else { break };
                (rest, address) = (&rest[end + 1..], false);
            }
            let Some(at) = rest.find("](") else {
                bare.push_str(rest);
                break;
            };
            bare.push_str(&rest[..at]);
            (rest, address) = (&rest[at + 2..], true);
        }
        let bare = bare.replace(['*', '[', ']'], "").replace("__", "");
        out.push_str(&bare.replace(['“', '”'], "\"").replace('’', "'"));
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` without what shows as nothing, or turns the text around it.
fn seen_only(text: &str) -> String {
    text.chars().filter(|c| !unseen(*c)).collect()
}

fn unseen(c: char) -> bool {
    (c.is_control() && !c.is_whitespace())
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// What of `text` is struck out: with `~~` around it.
fn struck(text: &str) -> Vec<Range<usize>> {
    let code = spans(text);
    let marks = text.match_indices("~~").map(|(at, _)| at);
    let marks: Vec<usize> = marks
        .filter(|at| !code.iter().any(|c| c.contains(at)))
        .collect();
    let pairs = marks.as_chunks::<2>().0.iter();
    pairs.map(|[from, to]| *from..to + 2).collect()
}

fn unstruck(text: &str) -> String {
    let mut out = text.to_owned();
    for r in struck(text).into_iter().rev() {
        out.replace_range(r, "");
    }
    out
}

/// What of `text` is code in a line, with its marks.
fn spans(text: &str) -> Vec<Range<usize>> {
    let marks: Vec<usize> = text.match_indices('`').map(|(at, _)| at).collect();
    let pairs = marks.as_chunks::<2>().0.iter();
    pairs.map(|[from, to]| *from..to + 1).collect()
}

/// The links of `text`: each with where its address begins, from its `(` on.
fn links(text: &str) -> Vec<(Range<usize>, usize)> {
    let code = spans(text);
    let mut out: Vec<(Range<usize>, usize)> = Vec::new();
    for (at, _) in text.match_indices("](") {
        let past = out.last().map_or(0, |(l, _)| l.end);
        let known = at < past || code.iter().any(|c| c.contains(&at));
        let from = text[past.min(at)..at].rfind('[').map(|f| past + f);
        let end = text[at..].find(')').map(|e| at + e + 1);
        if let (false, Some(from), Some(end)) = (known, from, end) {
            out.push((from..end, at + 1));
        }
    }
    out
}

/// `text` to find it in another, in lower case and without the marks that a quote may have or not,
/// with where in `text` each byte of it is. `all`: with what is struck out.
fn loose(text: &str, all: bool) -> (String, Vec<usize>) {
    let mut skip: Vec<Range<usize>> = links(text).into_iter().map(|(l, at)| at..l.end).collect();
    if !all {
        skip.extend(struck(text));
    }
    let (mut out, mut at) = (String::new(), Vec::new());
    for (n, c) in text.char_indices() {
        let mark = matches!(c, '*' | '`' | '[' | ']' | '_' | '|' | '~') || unseen(c);
        if mark || skip.iter().any(|s| s.contains(&n)) {
            continue;
        }
        match c {
            c if c.is_whitespace() && out.ends_with(' ') => continue,
            c if c.is_whitespace() => out.push(' '),
            '\u{201c}' | '\u{201d}' => out.push('"'),
            '\u{2019}' => out.push('\''),
            c => out.push(c.to_ascii_lowercase()),
        }
        at.resize(out.len(), n);
    }
    at.push(text.len());
    (out, at)
}

/// Every place where `quote` stands word for word in the texts of the source `from` (else in any):
/// where a line is just that, only those ("update" is not "update --check").
fn find(quote: &str, texts: &[Text], from: Option<usize>) -> Vec<Hit> {
    let quote = quote
        .trim()
        .trim_start_matches(['-', '>', '#', '*', '+', ' ']);
    // Its number in a list.
    let bare = quote.trim_start_matches(|c: char| c.is_ascii_digit());
    let bare =
        (bare.strip_prefix(". ").or(bare.strip_prefix(") "))).filter(|b| b.len() < quote.len());
    let given = bare.unwrap_or(quote).trim();
    let (quote, _) = loose(given, true);
    let quote = quote.trim().trim_end_matches(['.', '!', '?']);
    // Less than that stands anywhere.
    if quote.split(' ').count() < 2 || given.chars().count() < 8 {
        return Vec::new();
    }
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    let mut out: Vec<Hit> = Vec::new();
    for (t, text) in texts.iter().enumerate() {
        if from.is_some_and(|f| f != text.source) {
            continue;
        }
        for (n, block) in text.blocks.iter().enumerate() {
            let lines = text.of(n..n + 1);
            for all in [false, true] {
                let (low, places) = loose(block.body(), all);
                let mut some = false;
                for (at, _) in low.match_indices(quote) {
                    let after = low[at + quote.len()..].chars().next();
                    let before = low[..at].chars().next_back();
                    // `-5` is no `5`, and `30.5` no `30`.
                    let part = |c: Option<char>| c.is_some_and(|c| "-\u{2212}+.,$€£".contains(c));
                    let number = quote.starts_with(|c: char| c.is_ascii_digit());
                    if !edge(before) || (number && part(before)) || !edge(after) {
                        continue;
                    }
                    let (from, to) = (places[at], places[at + quote.len() - 1]);
                    let has = |l: &usize| {
                        let p = &text.lines[*l].part;
                        p.start <= to && p.end > from
                    };
                    let mut has = lines.clone().filter(has);
                    let Some(first) = has.next() else { continue };
                    let last = has.next_back().unwrap_or(first);
                    let line = loose(text.body(first), all).0;
                    let just = line.trim().trim_end_matches(['.', '!', '?']) == quote;
                    some = true;
                    out.push(Hit {
                        text: t,
                        lines: first..last + 1,
                        just,
                        dropped: all || block.ticked(),
                    });
                }
                if some {
                    break;
                }
            }
        }
    }
    let fine = out.iter().any(|h| !h.dropped);
    out.retain(|h| !(fine && h.dropped));
    let just = out.iter().any(|h| h.just);
    out.retain(|h| h.just || !just);
    out
}

/// Whether `text` says that something is not so, or not to be done.
fn denies(text: &str) -> bool {
    let low = text.to_lowercase();
    let words = low.split(|c: char| !(c.is_alphanumeric() || c == '\''));
    let not = [
        "not",
        "never",
        "no",
        "don't",
        "dont",
        "doesn't",
        "didn't",
        "isn't",
        "aren't",
        "can't",
        "cannot",
        "won't",
        "shouldn't",
        "mustn't",
        "without",
        "avoid",
        "stop",
        "instead",
        "nobody",
        "none",
        "neither",
        "nor",
        "skip",
        "except",
        "unless",
        "only",
    ];
    words.into_iter().any(|w| not.contains(&w))
}

/// Whether the sentence `text` says of the one beside it that it is not to be done ("Don't do this
/// yet.").
fn forbids(text: &str) -> bool {
    const IT: &[&str] = &[
        "this", "that", "it", "these", "those", "them", "yet", "now", "so", "either", "any",
    ];
    let words = words(text);
    words.len() <= 12
        && opens_with_no(&words.join(" "))
        && words.iter().any(|w| IT.contains(&w.as_str()))
}

/// Whether `said`, in lower case, begins as what tells not to do something.
fn opens_with_no(said: &str) -> bool {
    const NO: &[&str] = &[
        "don't",
        "dont",
        "do not",
        "never",
        "not yet",
        "not now",
        "wait",
        "no longer",
        "stop",
        "avoid",
        "hold off",
    ];
    let said = ["please ", "but ", "and ", "so ", "for now "]
        .iter()
        .fold(said, |s, w| s.strip_prefix(w).unwrap_or(s));
    NO.iter().any(|w| {
        let rest = said.strip_prefix(*w);
        rest.is_some_and(|r| r.is_empty() || r.starts_with(' '))
    })
}

fn words(text: &str) -> Vec<String> {
    let low = text.to_lowercase().replace('\u{2019}', "'");
    low.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The sentences of `text`: to a stop with a space after it, unless that is an abbreviation's or
/// stands in code or a link.
fn sentences(text: &str) -> Vec<Range<usize>> {
    const SHORT: &[&str] = &[
        "e.g.", "i.e.", "etc.", "vs.", "cf.", "approx.", "incl.", "no.",
    ];
    let low = text.to_ascii_lowercase();
    let mut whole = spans(text);
    whole.extend(links(text).into_iter().map(|(l, _)| l));
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut from = 0;
    let stops = text.match_indices(['.', '!', '?']).map(|(at, _)| at);
    let stops = stops.filter_map(|at| {
        let rest = &text[at + 1..];
        let left = rest.trim_start_matches(['*', '_', ')', '"', '\'', '\u{201d}', '\u{2019}', '~']);
        let word = low[..=at].rsplit([' ', '(', '*']).next()?;
        let inside = whole.iter().any(|w| w.contains(&at));
        (left.starts_with(' ') && !inside && !SHORT.contains(&word))
            .then(|| text.len() - left.len())
    });
    for to in stops.chain([text.len()]) {
        let lead = text[from..to].len() - text[from..to].trim_start().len();
        if !text[from..to].trim().is_empty() {
            out.push(from + lead..from + text[from..to].trim_end().len());
        }
        from = to;
    }
    out
}

/// `source` as GitHub shows it: without comments, and with what a tag strikes out in `~~`. Code stays
/// as it is.
fn shown(source: &str) -> String {
    let mut out = String::new();
    let (mut fence, mut hidden, mut gone) = (None, false, false);
    for line in source.lines() {
        let t = line.trim_start();
        if !hidden {
            fence = match (fence, fence_of(t)) {
                (None, Some(f)) => Some(f),
                (Some(f), Some(_)) if t.starts_with(f) => {
                    out.push_str(line);
                    out.push('\n');
                    fence = None;
                    continue;
                }
                (f, _) => f,
            };
        }
        if fence.is_some() {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let (mut rest, mut kept) = (line, String::new());
        loop {
            if hidden {
                let Some(end) = rest.find("-->") else { break };
                (rest, hidden) = (&rest[end + 3..], false);
            }
            let code = spans(rest);
            let mut opens = rest.match_indices("<!--").map(|(at, _)| at);
            let Some(at) = opens.find(|at| !code.iter().any(|c| c.contains(at))) else {
                kept.push_str(rest);
                break;
            };
            kept.push_str(&rest[..at]);
            (rest, hidden) = (&rest[at + 4..], true);
        }
        out.push_str(&strike(&kept, &mut gone));
        out.push('\n');
    }
    out
}

fn fence_of(line: &str) -> Option<&'static str> {
    ["```", "~~~"].into_iter().find(|f| line.starts_with(f))
}

/// `line` with what a tag strikes out in `~~`; `gone`: whether one is open.
fn strike(line: &str, gone: &mut bool) -> String {
    const TAGS: &[(&str, bool)] = &[
        ("<del>", true),
        ("<del ", true),
        ("<s>", true),
        ("<strike>", true),
        ("</del>", false),
        ("</s>", false),
        ("</strike>", false),
    ];
    let low = line.to_ascii_lowercase();
    let code = spans(line);
    let (mut out, mut from) = (String::new(), 0);
    let mut put = |part: &str, gone: bool| {
        let body = part.trim();
        if !gone || body.is_empty() {
            out.push_str(part);
            return;
        }
        // The mark of an item stays before it.
        let mark = match Kind::of(body) {
            Kind::Item => body.find(' ').map_or(0, |at| at + 1),
            _ => 0,
        };
        let at = part.len() - part.trim_start().len();
        out.push_str(&part[..at]);
        out.push_str(&body[..mark]);
        out.push_str(&format!("~~{}~~", body[mark..].trim()));
        out.push_str(&part[at + body.len()..]);
    };
    while let Some((at, tag, opens)) = TAGS
        .iter()
        .filter_map(|(t, o)| Some((from + low[from..].find(t)?, *t, *o)))
        .min()
    {
        let end = low[at..].find('>').map_or(line.len(), |e| at + e + 1);
        if code.iter().any(|c| c.contains(&at)) {
            put(&line[from..at + tag.len()], *gone);
            from = at + tag.len();
            continue;
        }
        put(&line[from..at], *gone);
        (from, *gone) = (end, opens);
    }
    put(&line[from..], *gone);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Para,
    Head(usize),
    Item,
    Row,
    /// A quoted line.
    Cite,
    /// A line of code, and of which piece.
    Code(usize),
    /// The line under a table's head, or one across the page.
    Rule,
}

impl Kind {
    fn of(line: &str) -> Kind {
        let level = line.bytes().take_while(|b| *b == b'#').count();
        let digits = line.bytes().take_while(u8::is_ascii_digit).count();
        let after = |n: usize, marks: &[&str]| {
            let rest = &line[n..];
            marks.iter().any(|m| rest.starts_with(m))
        };
        let rule = |with: &str| line.len() > 2 && line.chars().all(|c| with.contains(c));
        match line {
            l if l.starts_with('|') && l.contains('-') && rule("|-: ") => Kind::Rule,
            l if l.starts_with('|') => Kind::Row,
            _ if rule("- ") || rule("* ") || rule("_ ") => Kind::Rule,
            l if l.starts_with('>') => Kind::Cite,
            _ if (1..=6).contains(&level) && after(level, &[" "]) => Kind::Head(level),
            _ if after(0, &["- ", "* ", "+ "]) => Kind::Item,
            _ if (1..=4).contains(&digits) && after(digits, &[". ", ") "]) => Kind::Item,
            _ => Kind::Para,
        }
    }
}

/// A line of a list, a row, a heading, a line of code, or a paragraph.
struct Block {
    kind: Kind,
    text: String,
    /// How far in it begins.
    deep: usize,
}

impl Block {
    /// What it says, without its mark.
    fn body(&self) -> &str {
        match self.kind {
            Kind::Item => self.text.split_once(' ').map_or("", |(_, b)| b),
            Kind::Head(_) => self.text.trim_start_matches(['#', ' ']),
            Kind::Cite => self.text.trim_start_matches(['>', ' ']),
            _ => &self.text,
        }
    }

    fn code(&self) -> bool {
        matches!(self.kind, Kind::Code(_))
    }

    /// One of several that belong together.
    fn listed(&self) -> bool {
        !matches!(self.kind, Kind::Para | Kind::Head(_) | Kind::Rule)
    }

    /// Done.
    fn ticked(&self) -> bool {
        let body = self.body();
        self.kind == Kind::Item && (body.starts_with("[x]") || body.starts_with("[X]"))
    }

    /// A remark in code.
    fn remark(&self) -> bool {
        self.code() && (self.text.starts_with("# ") || self.text.starts_with("//"))
    }

    fn number(&self) -> Option<u32> {
        let mark = self.text.split(' ').next()?;
        let n = mark.strip_suffix(['.', ')'])?.parse().ok();
        n.filter(|_| self.kind == Kind::Item)
    }

    /// A heading, or a line of its own in bold.
    fn titles(&self) -> bool {
        let bold = || {
            let t = self.text.trim_end_matches([':', '.']);
            let t = t.strip_prefix("**").and_then(|t| t.strip_suffix("**"));
            t.is_some_and(|t| !t.contains("**") && t.chars().count() <= 80)
        };
        matches!(self.kind, Kind::Head(_)) || (self.kind == Kind::Para && bold())
    }

    fn leads(&self) -> bool {
        plain(self.body()).ends_with(':')
    }
}

fn blocks(source: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let (mut fence, mut pieces, mut open) = (None, 0, false);
    for l in source.lines() {
        let line = l.trim();
        let deep = l.len() - l.trim_start().len();
        if let Some(f) = fence_of(line).filter(|f| fence.is_none_or(|own| own == *f)) {
            fence = if fence.is_some() { None } else { Some(f) };
            pieces += usize::from(fence.is_some());
            open = false;
            continue;
        }
        if fence.is_some() {
            let kind = Kind::Code(pieces);
            match out.last_mut().filter(|b| b.kind == kind) {
                // One command over lines.
                Some(b) if b.text.ends_with(" \\") => {
                    b.text.truncate(b.text.len() - 1);
                    b.text.push_str(line);
                }
                _ if line.is_empty() => {}
                _ => out.push(Block {
                    kind,
                    text: line.to_owned(),
                    deep,
                }),
            }
            continue;
        }
        if line.is_empty() {
            open = false;
            continue;
        }
        let kind = Kind::of(line);
        // A sentence may run over lines. "Right:" begins something else, and so does a line that
        // is not of the item above it.
        let said = plain(line);
        let small = said.starts_with(|c: char| !c.is_uppercase());
        let label = said.ends_with(':') && !small && said.split(' ').count() <= 6;
        let on = |b: &Block| match b.kind {
            Kind::Para => !b.titles(),
            Kind::Cite => true,
            Kind::Item => deep > b.deep || small,
            _ => false,
        };
        match out.last_mut() {
            Some(b) if open && kind == Kind::Para && !label && on(b) => {
                b.text.push(' ');
                b.text.push_str(line);
            }
            _ => out.push(Block {
                text: line.to_owned(),
                kind,
                deep,
            }),
        }
        open = true;
    }
    out
}

/// The items that item (or row, or line of code) `n` is in, the nearest first.
fn parents(blocks: &[Block], n: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if !blocks[n].listed() {
        return out;
    }
    let mut deep = blocks[n].deep;
    for i in (0..n).rev() {
        let b = &blocks[i];
        if matches!(b.kind, Kind::Head(_)) || deep == 0 {
            break;
        }
        if b.kind == Kind::Item && b.deep < deep {
            deep = b.deep;
            out.push(i);
        }
    }
    out
}

/// The first and the last block of what `n` is one of: a list with all that is in it and the code or
/// the table right after it, a table, a piece of code, quoted lines. A paragraph is by itself.
fn list(blocks: &[Block], n: usize) -> (usize, usize) {
    let me = blocks[n].kind;
    if !blocks[n].listed() {
        return (n, n);
    }
    let same = |b: &Block| match me {
        Kind::Row => matches!(b.kind, Kind::Row | Kind::Rule),
        _ => b.kind == me,
    };
    if me != Kind::Item {
        let from = blocks[..n].iter().rev().take_while(|b| same(b)).count();
        let to = blocks[n..].iter().take_while(|b| same(b)).count();
        let (first, last) = (n - from, n + to - 1);
        // Right under an item it is of that list.
        let above = first.checked_sub(1).filter(|i| blocks[*i].listed());
        return match above.map(|i| list(blocks, i)) {
            Some((f, l)) => (f, l.max(last)),
            None => (first, last),
        };
    }
    // Whether the items `i` and `j`, with none between, are of one list: no heading is between them,
    // and no paragraph, unless it is of the item or the numbers go on after it.
    let on = |i: usize, j: usize| {
        let deep = blocks[i].deep.min(blocks[j].deep);
        let mut between = blocks[i + 1..j].iter();
        let mut apart = false;
        for b in between.by_ref() {
            if matches!(b.kind, Kind::Head(_)) {
                return false;
            }
            apart |= b.kind == Kind::Para && b.deep <= deep;
        }
        let same = |b: &&Block| b.kind == Kind::Item && b.deep == blocks[j].deep;
        let before = blocks[..=i].iter().rev().find(same);
        let before = before.and_then(Block::number);
        !apart || before.is_some_and(|n| blocks[j].number() == Some(n + 1))
    };
    let item = |i: &usize| blocks[*i].kind == Kind::Item;
    let (mut first, mut last) = (n, n);
    while let Some(i) = (0..first).rev().find(item).filter(|i| on(*i, first)) {
        first = i;
    }
    while let Some(j) = (last + 1..blocks.len()).find(item).filter(|j| on(last, *j)) {
        last = j;
    }
    let more = blocks[last + 1..]
        .iter()
        .take_while(|b| b.listed() || b.kind == Kind::Rule);
    (first, last + more.count())
}

/// What stands over block `n`, whose list begins at `first`, and says what it is, the nearest first:
/// the items it is in, the line that leads it in, and its headings.
fn over(blocks: &[Block], n: usize, first: usize) -> Vec<&Block> {
    let mut out: Vec<&Block> = parents(blocks, n).into_iter().map(|i| &blocks[i]).collect();
    let me = &blocks[n];
    if !matches!(me.kind, Kind::Head(_)) {
        let lead = first.checked_sub(1).map(|i| &blocks[i]);
        // "Never do the following." leads in, too.
        let bars = |b: &Block| {
            let said = plain(b.body());
            let last = sentences(&said).pop().map(|r| said[r].to_owned());
            b.leads() || last.is_some_and(|l| opens_with_no(&words(&l).join(" ")))
        };
        out.extend(lead.filter(|b| b.kind == Kind::Para && !b.titles() && bars(b)));
        // The nearest line in bold, which may stand in the list.
        let near = blocks[..n].iter().rev();
        let mut near = near.take_while(|b| !matches!(b.kind, Kind::Head(_)));
        out.extend(near.find(|b| b.titles()));
    }
    let mut level = match me.kind {
        Kind::Head(l) => l,
        _ => 7,
    };
    for b in blocks[..n].iter().rev() {
        if let Kind::Head(l) = b.kind {
            if l < level {
                level = l;
                out.push(b);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
