//! What the owner is to do, as the texts that say it have it. A judge quotes lines; code finds each in
//! its source and shows the passage it stands in, as written: the line that leads it in, its heading,
//! its whole list and the sentence after it. Only the quoted lines are steps. What the lines around
//! them mean is the owner's to read: no code decides that "Already done:" makes a list no job.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use super::named::{is_named, names_it, Named};
use crate::fleet::looks;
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

/// What another message than the one that asks is called.
const EARLIER: &str = "an earlier message";
const LATER: &str = "a later message";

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
}

/// A text the judge was given.
struct Text {
    /// Of the messages 0, else of `named` one before.
    source: usize,
    /// What its steps are said to be from.
    from: String,
    link: Option<String>,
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
    fn of_message(said: &Said) -> Text {
        let from = match said.when {
            When::Asks => "message",
            When::Earlier => EARLIER,
            When::Later => LATER,
        };
        Text::new(0, from.to_owned(), None, &said.text, true)
    }

    /// `comments`: those in HTML are there to read.
    fn new(source: usize, from: String, link: Option<String>, text: &str, comments: bool) -> Text {
        let lined = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut blocks = blocks(&shown(&lined, comments));
        for b in &mut blocks {
            let words = matches!(b.kind, Kind::Para | Kind::Item | Kind::Cite);
            b.bare = words && wordless(b.body());
            b.marks = Marks::of(if b.code() { "" } else { b.body() });
        }
        let mut lines = Vec::new();
        for (block, b) in blocks.iter().enumerate() {
            let body = b.body();
            let whole = !matches!(b.kind, Kind::Para | Kind::Item)
                || (b.kind == Kind::Item && b.read().chars().count() <= ItemBrief::STEP_MAX);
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
            from,
            link,
            hash: hash(text),
            blocks,
            lines,
        }
    }

    fn hash(&self) -> String {
        self.hash.clone()
    }

    fn step(&self, says: String) -> TodoStep {
        TodoStep {
            text: says,
            from: self.from.clone(),
            link: self.link.clone(),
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
        if let Some(over) = before(b, first) {
            out.extend(self.of(over + 1..first).map(|l| (l, false)));
            let all = self.of(over..over + 1);
            // All of one that leads in; of another paragraph above one only the end.
            let lead = !single || b[over].titles() || b[over].leads();
            let end = all.end.saturating_sub(1);
            if b[over].titles() || b[over].kind == Kind::Para {
                let from = if lead { all.start } else { end };
                // Also what it says before not to do.
                let says = |l: usize| lead && (l == end || forbids(&self.plain(l)));
                out.extend((from..all.end).map(|l| (l, says(l))));
            }
        }
        // Those over it that say not to do it stand before the step, too.
        for h in over(b, n, first).into_iter().filter(|h| h.titles()) {
            if !self.not_to_do(h).is_empty() {
                let at = b.iter().position(|o| std::ptr::eq(o, h));
                out.extend(
                    at.into_iter()
                        .flat_map(|h| self.of(h..h + 1))
                        .map(|l| (l, true)),
                );
            }
        }
        let mut heads = (0..first).rev();
        if let Some(h) = heads.find(|h| b[*h].titles()) {
            for l in self.of(h..h + 1) {
                out.entry(l).or_insert(false);
            }
        }
        let after = (last + 1..b.len()).find(|i| !b[*i].bare);
        if let Some(after) = self.para(after) {
            out.extend(self.of(last + 1..after).map(|l| (l, false)));
            out.insert(self.of(after..after + 1).start, false);
        }
        if let Some(r) = self.remark_over(n) {
            out.extend(self.of(r..r + 1).map(|l| (l, true)));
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

    /// What `b`, over some steps, says of not doing them, the last first.
    fn not_to_do(&self, b: &Block) -> Vec<String> {
        let o = b.read();
        let mut all: Vec<&str> = sentences(&o).into_iter().map(|r| &o[r]).collect();
        let last = all.pop().filter(|l| denies(l) && !tells_to_do(l));
        // Of a paragraph those stand over the steps ([`Text::around`]).
        let own = b.kind == Kind::Para && !b.titles();
        let more = all.into_iter().rev().filter(|s| !own && forbids(s));
        last.into_iter().chain(more).map(str::to_owned).collect()
    }

    /// Whether the line shows no words.
    fn wordless(&self, line: usize) -> bool {
        let code = self.blocks[self.lines[line].block].code();
        !code && wordless(self.body(line))
    }

    /// The remark over the line of code `n`.
    fn remark_over(&self, n: usize) -> Option<usize> {
        let kind = &self.blocks[n].kind;
        let mut above = (0..n).rev().take_while(|b| self.blocks[*b].kind == *kind);
        above.find(|b| self.blocks[*b].remark())
    }

    /// What `lines` say, as their source has it, with what stands over them where that denies them.
    /// What stands right beside them is not looked at: it is shown with them. None where that is too
    /// long to show.
    fn says(&self, lines: &Range<usize>) -> Option<String> {
        let n = self.lines[lines.start].block;
        let said: Vec<String> = lines.clone().map(|l| self.plain(l)).collect();
        let mut said = said.join(" ").trim().to_owned();
        let (first, _) = list(&self.blocks, n);
        let mut told = |over: &str| said = format!("{}: {said}", over.trim_end_matches([':', '.']));
        if let Some(r) = self.remark_over(n).map(|r| self.blocks[r].text.as_str()) {
            let r = r.trim_start_matches(['#', '/', ' ']);
            if denies(r) && !tells_to_do(r) {
                told(r);
            }
        }
        for b in over(&self.blocks, n, first) {
            self.not_to_do(b).iter().for_each(|s| told(s));
        }
        (!said.is_empty() && said.chars().count() <= ItemBrief::STEP_MAX).then_some(said)
    }

    fn plain(&self, line: usize) -> String {
        let l = &self.lines[line];
        let block = &self.blocks[l.block];
        let body = self.body(line);
        match block.kind {
            Kind::Code(_) => seen_only(body).trim().to_owned(),
            Kind::Row => {
                let row = block.marks.read(block.body(), l.part.clone());
                let row = row.strip_prefix('|').unwrap_or(&row);
                row.strip_suffix('|').unwrap_or(row).trim().to_owned()
            }
            _ => {
                let tick = if body.starts_with("[ ]") { 3 } else { 0 };
                let part = l.part.start + tick..l.part.end;
                block.marks.read(block.body(), part)
            }
        }
    }

    /// The short paragraphs right above and below the lines `shown`, with the steps from the line
    /// `first` to `last`: they may say something of those.
    fn beside(&self, shown: &BTreeMap<usize, bool>, first: usize, last: usize) -> Vec<usize> {
        const MOST: usize = 3;
        const LONG: usize = 300;
        let short = |n: usize| {
            let b = &self.blocks[n];
            let lines = self.of(n..n + 1);
            let small = lines.len() <= MOST && b.text.chars().count() <= LONG;
            (b.kind == Kind::Para && !b.titles() && small).then_some(lines)
        };
        let from = (0..first)
            .rev()
            .take_while(|l| shown.contains_key(l))
            .last();
        let to = (last + 1..self.lines.len())
            .take_while(|l| shown.contains_key(l))
            .last();
        let from = self.lines[from.unwrap_or(first)].block;
        let to = self.lines[to.unwrap_or(last)].block;
        // One that is shown in part, and those next to it.
        let to_up = from;
        let from = match self.blocks[from].titles() {
            true => 0..0,
            false => 0..from + 1,
        };
        let up = from.rev().take(MOST + 1);
        let down = (to..self.blocks.len()).take(MOST + 1);
        let up = up.map(short).enumerate();
        let down = down.map(short).enumerate();
        // Nothing behind one that is only shown in part.
        let whole = |n: usize| self.of(n..n + 1).all(|l| shown.contains_key(&l));
        let (up_on, down_on) = (whole(to_up), whole(to));
        let up = up.take_while(|(n, l)| l.is_some() || (*n == 0 && up_on));
        let down = down.take_while(|(n, l)| l.is_some() || (*n == 0 && down_on));
        let all = up.chain(down);
        all.filter_map(|(_, l)| l).flatten().collect()
    }

    /// The line as written.
    fn written(&self, line: usize) -> String {
        let l = &self.lines[line];
        let block = &self.blocks[l.block];
        let whole = l.part == (0..block.body().len());
        // Bold over several sentences: without the half that stands in this one.
        let text = match whole {
            true => block.text.clone(),
            false => block.marks.halved(block.body(), l.part.clone()),
        };
        seen_only(&text).trim_end().to_owned()
    }
}

/// The steps a judge quoted from `said`, what the session said, or from `named`, each found in its
/// source, with the passages they stand in, and every other place that may have some; `also`: those
/// that are known already. The same texts and quotes give the same lines, in the order of the texts.
/// What an earlier look marked (`was`) stays while what asks and its sources are the same and nothing
/// was said since, whatever is quoted this time: only new steps are added.
pub fn grounded(
    steps: Vec<TodoStep>,
    said: &[Said],
    named: &[Named],
    also: Vec<TodoAlso>,
    was: &[TodoRead],
) -> Steps {
    let mut texts: Vec<Text> = said.iter().map(Text::of_message).collect();
    for (n, named) in named.iter().enumerate() {
        let (title, link) = (&named.title, &named.link);
        let of = |t: &String| Text::new(n + 1, title.clone(), Some(link.clone()), t, false);
        texts.extend(named.texts.iter().map(of));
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
                found.push((hit.text, lines, text.step(says)));
            }
        }
    }
    let sources = Sources::of(said, named);
    let mut kept = sources.kept(&texts, named, was);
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
    // Those there is no room for are still told as steps.
    let extra = found.split_off(found.len().min(ItemBrief::STEPS));
    let extra: Vec<(usize, Range<usize>)> = extra.into_iter().map(|(t, l, _)| (t, l)).collect();
    found.sort_by_key(|(t, l, _)| (*t, l.start));
    // Right after the last step of each text, whatever it says.
    let mut after: BTreeMap<usize, usize> = BTreeMap::new();
    let mut first: BTreeMap<usize, usize> = BTreeMap::new();
    let marked = found.iter().map(|(t, l, _)| (t, l));
    for (t, l) in marked.chain(extra.iter().map(|(t, l)| (t, l))) {
        let end = after.entry(*t).or_default();
        *end = l.end.max(*end);
        let start = first.entry(*t).or_insert(l.start);
        *start = l.start.min(*start);
    }
    for (t, end) in &after {
        for l in texts[*t].beside(&shown[*t], first[t], end - 1) {
            shown[*t].entry(l).or_insert(false);
        }
    }
    // And right before and after each step: it may turn that around.
    let mut beside: HashSet<(usize, usize)> = HashSet::new();
    let marked = found.iter().map(|(t, l, _)| (t, l));
    for (t, l) in marked.chain(extra.iter().map(|(t, l)| (t, l))) {
        let next = Some(l.end).filter(|n| *n < texts[*t].lines.len());
        // To the next line with words: a picture says nothing of it.
        let says = |n: &usize| !texts[*t].wordless(*n);
        let to_up = (0..l.start).rev().find(says).unwrap_or(l.start);
        let end = texts[*t].lines.len();
        let to_down = next.map_or(l.end, |n| (n..end).find(says).map_or(end, |n| n + 1));
        for n in (to_up..l.start).chain(l.end..to_down) {
            shown[*t].entry(n).or_insert(false);
            beside.insert((*t, n));
        }
    }
    after.retain(|t, l| *l < texts[*t].lines.len());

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
    let near = (&after, &beside);
    let passages = passages(&texts, &shown, (&found, &extra), near, said);
    // As its source has it: what is open is cut out after.
    let read = sources.read(&texts, named, &found);
    for (_, _, step) in &mut found {
        let open = step.open;
        cut_out(step, open);
    }

    let mut places = places(&texts, &shown, &missed, said, named);
    places.extend(also.into_iter().map(|a| (None, a)));
    places.extend(web(said, &passages));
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
    // In a table a `|` of the value's own has a mark before it.
    let own = |t: &str| match said.contains(" | ") {
        true => t.replace("\\|", "|"),
        false => t.to_owned(),
    };
    (named && !value.is_empty()).then(|| (own(name), own(value)))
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
/// what says what they are stay, with the lines right beside them, and then what is nearest to them.
fn passages(
    texts: &[Text],
    shown: &[BTreeMap<usize, bool>],
    (found, extra): (&[Found], &[(usize, Range<usize>)]),
    (after, beside): (&BTreeMap<usize, usize>, &HashSet<(usize, usize)>),
    said: &[Said],
) -> Vec<TodoPassage> {
    let step = |t: usize, l: usize| {
        let of = found.iter().position(|f| f.0 == t && f.1.contains(&l));
        of.map(|n| n as u32)
    };
    let extra = |t: usize, l: usize| extra.iter().any(|(e, of)| *e == t && of.contains(&l));
    let mut all = Vec::new();
    for (t, lines) in shown.iter().enumerate() {
        let near: Vec<usize> = (lines.keys().copied())
            .filter(|l| step(t, *l).is_some() || extra(t, *l))
            .collect();
        for (l, over) in lines {
            let far = near.iter().map(|n| n.abs_diff(*l)).min();
            let rank = match step(t, *l) {
                Some(_) => 0,
                None if extra(t, *l) || *over || beside.contains(&(t, *l)) => 1,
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
                extra: extra(t, *l),
                joined: *l > 0 && text.lines[l - 1].block == text.lines[*l].block,
                code: block.code(),
            }
        };
        let other = said.get(t).filter(|s| s.when != When::Asks);
        out.push(TodoPassage {
            from: text.from.clone(),
            link: text.link.clone(),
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
            When::Earlier => EARLIER,
            When::Later => LATER,
        }
        .to_owned(),
        at: s.at.filter(|_| s.when != When::Asks),
        why,
        ..TodoAlso::default()
    };
    // One that the owner has the steps of before them already is no other place.
    let read = (said.iter().zip(shown)).any(|(s, l)| s.when == When::Asks && !l.is_empty());
    if missed.contains(&0) && !read {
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

/// The web pages that what asks links to, or a passage does: nobody read them. Issues are told by
/// their numbers.
fn web(said: &[Said], passages: &[TodoPassage]) -> Vec<(Option<Near>, TodoAlso)> {
    let of = |text: &str, near: Near| {
        let pages = looks::pages(text).into_iter();
        let pages = pages.filter(|l| looks::Numbered::at(&l.target).is_none());
        let page = move |l: looks::Look| TodoAlso {
            label: l.label,
            link: Some(l.target),
            why: vec![TodoAlso::SKIPPED.to_owned()],
            ..TodoAlso::default()
        };
        pages
            .map(move |l| (Some(near), page(l)))
            .collect::<Vec<_>>()
    };
    let asks = said.iter().filter(|s| s.when == When::Asks);
    let asks = asks.flat_map(|s| of(&s.text, Near::Asks));
    let lines = passages.iter().flat_map(|p| &p.lines);
    asks.chain(lines.flat_map(|l| of(&l.text, Near::Passage)))
        .collect()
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
    /// It said more since, whatever that says of the steps.
    more: bool,
}

impl<'a> Sources<'a> {
    fn of(said: &'a [Said], named: &[Named]) -> Sources<'a> {
        let asks: Vec<&Said> = said.iter().filter(|s| s.when == When::Asks).collect();
        let is = |n: &usize| {
            asks.iter()
                .any(|s| names_it(&s.text, &place_of(&named[*n])))
        };
        let named = (0..named.len()).filter(is).collect();
        let more = said.iter().any(|s| s.when == When::Later);
        Sources { asks, named, more }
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

    /// Of the messages that ask, each as it was said then.
    fn hash(&self) -> String {
        let alone = self.asks.iter().all(|s| s.again);
        let asks = self.asks.iter().filter(|s| alone || !s.again);
        let asks: Vec<_> = asks.map(|s| (&s.text, s.dialog, s.at)).collect();
        hash(&format!("{asks:?}"))
    }

    /// The steps that an earlier look marked, where nothing it read is another by now.
    fn kept(&self, texts: &[Text], named: &[Named], was: &[TodoRead]) -> Vec<Found> {
        if self.more {
            return Vec::new();
        }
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
                    ..texts[t].step(s)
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

/// `text` on one line, without markdown's marks, links' addresses and what is struck out; what it has
/// as code stays as it is, but for the marks around it. Only marks that stand in pairs around words go:
/// whatever may be of a value or a path ("*.js", "__init__", "list[0]") stays.
pub fn plain(text: &str) -> String {
    Marks::of(text).read(text, 0..text.len())
}

/// Which bytes of a text are markdown's marks.
#[derive(Default)]
struct Marks {
    /// These, links' addresses and what is struck out.
    drop: Vec<bool>,
    code: Vec<bool>,
    /// Where each half of a pair of `*` or `_` stands: how many it is, and where the other is.
    pairs: BTreeMap<usize, (usize, usize)>,
}

impl Marks {
    fn of(text: &str) -> Marks {
        let spans = spans(text);
        let code = flags(text.len(), spans.iter().cloned());
        let mut drop = flags(text.len(), struck_but(text, &code));
        let mut mark = |r: Range<usize>| drop[r].fill(true);
        for r in spans {
            let wide = text[r.clone()].bytes().take_while(|b| *b == b'`').count();
            mark(r.start..r.start + wide);
            mark(r.end - wide..r.end);
        }
        let links = links_but(text, &code);
        for (l, at) in &links {
            mark(l.start..l.start + 1);
            mark(at - 1..l.end);
        }
        let links = links.into_iter().map(|(l, at)| at..l.end);
        let mut skip = flags(text.len(), links);
        skip.iter_mut().zip(&code).for_each(|(s, c)| *s |= c);
        let mut pairs = BTreeMap::new();
        for (from, to, wide) in emphasis(text, &skip) {
            mark(from..from + wide);
            mark(to..to + wide);
            pairs.insert(from, (wide, to));
            pairs.insert(to, (wide, from));
        }
        Marks { drop, code, pairs }
    }

    /// The `part` of `text`, whose marks these are, as it is read.
    fn read(&self, text: &str, part: Range<usize>) -> String {
        let mut out = String::new();
        for (n, c) in text[part.clone()].char_indices() {
            let n = part.start + n;
            if self.drop[n] || unseen(c) {
                continue;
            }
            match c {
                '\u{201c}' | '\u{201d}' if !self.code[n] => out.push('"'),
                '\u{2019}' if !self.code[n] => out.push('\''),
                c => out.push(c),
            }
        }
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The `part` of `text` as written, without the halves of pairs that end outside it.
    fn halved(&self, text: &str, part: Range<usize>) -> String {
        let (mut out, mut from) = (String::new(), part.start);
        for (at, (wide, other)) in self.pairs.range(part.clone()) {
            if !part.contains(other) {
                out.push_str(&text[from..*at]);
                from = at + wide;
            }
        }
        out + &text[from..part.end]
    }
}

/// For each of `len` bytes, whether one of `of` has it.
fn flags(len: usize, of: impl IntoIterator<Item = Range<usize>>) -> Vec<bool> {
    let mut out = vec![false; len];
    for r in of {
        out[r].fill(true);
    }
    out
}

/// The pairs of `*` and `_` around words of `text` but where `skip` says: where each begins and how
/// many it is. One inside a word or beside a path is none, and what `_` stands around are more words
/// than one ("__init__" is a name).
fn emphasis(text: &str, skip: &[bool]) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    // By the mark and how many it is, and whether there was a space since.
    let mut open: HashMap<(u8, usize), usize> = HashMap::new();
    let mut space = 0;
    let bytes = text.as_bytes();
    let mut n = 0;
    while n < bytes.len() {
        let b = bytes[n];
        if b == b'\n' {
            open.clear();
        }
        if b.is_ascii_whitespace() {
            space = n;
        }
        if skip[n] || !matches!(b, b'*' | b'_') {
            n += 1;
            continue;
        }
        let run = bytes[n..].iter().take_while(|c| **c == b).count();
        let (at, end) = (n, n + run);
        n = end;
        if run > 3 {
            continue;
        }
        let before = text[..at].chars().next_back();
        let mut rest = text[end..].chars();
        let (after, second) = (rest.next(), rest.next());
        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        let out_of = |c: Option<char>, marks: &str| {
            c.is_none_or(|c| c.is_whitespace() || marks.contains(c) || "*_~`|".contains(c))
        };
        let of = |c: Option<char>, marks: &str| {
            word(c)
                || c.is_some_and(|c| marks.contains(c) || "*_~`".contains(c) || c as u32 > 0x2020)
        };
        let dot = if run == 1 { "" } else { "." };
        let opens = out_of(before, "([{\"'\u{201c}\u{2018}\u{2013}\u{2014}:;,")
            && of(after, &format!("\"'\u{201c}\u{2018}([<$#@+{dot}"));
        let closes = of(before, &format!("!?:;,)]>\"'\u{201d}\u{2019}%{dot}"))
            && out_of(
                after,
                ".,;:!?)]}\"'\u{201d}\u{2019}\u{2013}\u{2014}\u{2026}",
            )
            && !(after.is_some_and(|c| ".,:".contains(c)) && word(second));
        let other = open.get(&(b, run)).copied().filter(|_| closes);
        match other.filter(|o| b == b'*' || space > *o) {
            Some(from) => {
                out.push((from, at, run));
                open.remove(&(b, run));
            }
            None if opens => {
                open.insert((b, run), at);
            }
            None => {}
        }
    }
    out
}

/// Whether `text`, with its markdown, has no words: a mark or a tag alone, a space, a picture. A sign
/// ("\u{274c}") says something, and so do a link in angle brackets and whatever is code.
pub fn wordless(text: &str) -> bool {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '-';
    // `<br>`, `</details>`, `<img src="a.png">`, a comment. Not `<https://...>`, `<me@shop.example>`.
    let tag = |t: &str| {
        let name = t[1..].strip_prefix('/').unwrap_or(&t[1..]);
        let rest = name.trim_start_matches(is_name);
        t.starts_with("<!--")
            || (name.starts_with(|c: char| c.is_ascii_alphabetic())
                && rest.starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>'))
    };
    let entity = |t: &str| {
        let end = t
            .bytes()
            .take(10)
            .position(|b| b == b';')
            .filter(|n| *n > 1)?;
        let name = t[1..end].strip_prefix('#').unwrap_or(&t[1..end]);
        name.chars()
            .all(|c| c.is_ascii_alphanumeric())
            .then_some(end + 1)
    };
    let mut code = spans(text).into_iter().peekable();
    let (mut at, mut tags, mut pictures) = (0, true, true);
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        // Code in what was cut is part of that.
        while code.next_if(|r| r.start < at).is_some() {}
        if let Some(r) = code.next_if(|r| r.start == at) {
            if text[r.clone()].contains(|c: char| c != '`' && !c.is_whitespace()) {
                return false;
            }
            at = r.end;
            continue;
        }
        let cut = match c {
            '!' if pictures && rest.starts_with("![") => {
                let end = rest
                    .find("](")
                    .and_then(|n| Some(n + rest[n..].find(')')? + 1));
                pictures = end.is_some();
                end
            }
            '<' if tags && tag(rest) => {
                let end = rest.find('>').map(|n| n + 1);
                tags = end.is_some();
                end
            }
            '&' => entity(rest),
            _ => None,
        };
        let shows = c.is_ascii_alphanumeric() || !(c.is_ascii() || c.is_whitespace() || unseen(c));
        if cut.is_none() && shows {
            return false;
        }
        at += cut.unwrap_or(c.len_utf8());
    }
    true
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
    struck_but(text, &flags(text.len(), spans(text)))
}

/// [`struck`], where `code` says what is code.
fn struck_but(text: &str, code: &[bool]) -> Vec<Range<usize>> {
    let marks = text.match_indices("~~").map(|(at, _)| at);
    let marks: Vec<usize> = marks.filter(|at| !code[*at]).collect();
    let pairs = marks.as_chunks::<2>().0.iter();
    pairs.map(|[from, to]| *from..to + 2).collect()
}

/// What of `text` is code in a line, with its marks: as many at its end as at its start.
pub(crate) fn spans(text: &str) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (at, _) in text.match_indices('`') {
        match runs.last_mut().filter(|r| r.end == at) {
            Some(r) => r.end = at + 1,
            None => runs.push(at..at + 1),
        }
    }
    // The next one as long.
    let mut next: Vec<Option<usize>> = vec![None; runs.len()];
    let mut last: HashMap<usize, usize> = HashMap::new();
    for (n, r) in runs.iter().enumerate().rev() {
        next[n] = last.insert(r.len(), n);
    }
    let (mut out, mut n) = (Vec::new(), 0);
    while n < runs.len() {
        n = match next[n] {
            Some(end) => {
                out.push(runs[n].start..runs[end].end);
                end + 1
            }
            None => n + 1,
        };
    }
    out
}

/// The links of `text`: each with where its address begins, from its `(` on.
fn links(text: &str) -> Vec<(Range<usize>, usize)> {
    links_but(text, &flags(text.len(), spans(text)))
}

/// [`links`], where `code` says what is code. "run[0](1)" is none.
fn links_but(text: &str, code: &[bool]) -> Vec<(Range<usize>, usize)> {
    /// The longest label or address.
    const MOST: usize = 2000;
    let mut out: Vec<(Range<usize>, usize)> = Vec::new();
    for (at, _) in text.match_indices("](") {
        let past = out.last().map_or(0, |(l, _)| l.end);
        if at < past || code[at] {
            continue;
        }
        let start = past.max(text.floor_char_boundary(at.saturating_sub(MOST)));
        let Some(from) = text[start..at].rfind('[').map(|f| start + f) else {
            continue;
        };
        let word = text[..from].chars().next_back();
        let mut deep = 0;
        let end = text[at + 1..].bytes().take(MOST).position(|b| {
            deep += match b {
                b'(' => 1,
                b')' => -1,
                _ => 0,
            };
            deep == 0 || b == b'\n'
        });
        let end = end.map(|e| at + 1 + e).filter(|e| deep == 0 && *e > at + 2);
        let Some(end) = end.filter(|_| !word.is_some_and(char::is_alphanumeric)) else {
            continue;
        };
        out.push((from..end + 1, at + 1));
    }
    out
}

/// `text` to find it in another, in lower case and without the marks that a quote may have or not,
/// with where in `text` each byte of it is. `all`: with what is struck out.
fn loose(text: &str, all: bool) -> (String, Vec<usize>) {
    let mut skip = flags(text.len(), links(text).into_iter().map(|(l, at)| at..l.end));
    if !all {
        struck(text).into_iter().for_each(|r| skip[r].fill(true));
    }
    let (mut out, mut at) = (String::new(), Vec::new());
    for (n, c) in text.char_indices() {
        let mark = matches!(c, '*' | '`' | '[' | ']' | '_' | '|' | '~') || unseen(c);
        if mark || skip[n] {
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
            let parts = &text.lines[lines.clone()];
            for all in [false, true] {
                let (low, places) = loose(block.body(), all);
                let mut some = false;
                let mut just: Option<(usize, bool)> = None;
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
                    let first = parts.partition_point(|l| l.part.end <= from);
                    let last = parts.partition_point(|l| l.part.start <= to);
                    if first >= last {
                        continue;
                    }
                    let (first, last) = (lines.start + first, lines.start + last - 1);
                    // Many may be in one line.
                    let same = just.filter(|(l, _)| *l == first).map(|(_, j)| j);
                    let is = || {
                        let line = loose(text.body(first), all).0;
                        line.trim().trim_end_matches(['.', '!', '?']) == quote
                    };
                    let one = same.unwrap_or_else(is);
                    just = Some((first, one));
                    some = true;
                    out.push(Hit {
                        text: t,
                        lines: first..last + 1,
                        just: one,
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

/// Whether the line `text` over some steps tells to do them, and only then how not to ("Run these in
/// your own terminal, not in a container:"). In doubt, no.
fn tells_to_do(text: &str) -> bool {
    let parts = text.split([',', ';', '(', '\u{2013}', '\u{2014}']);
    let mut parts = parts.map(str::trim).filter(|p| !p.is_empty()).peekable();
    let does = parts.peek().is_some_and(|p| instructs(p) && !denies(p));
    does && !parts.any(|p| opens_with_no(&words(p).join(" ")))
}

/// Whether `text` says that something is not so, or not to be done.
pub(crate) fn denies(text: &str) -> bool {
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
    let links = links(text).into_iter().map(|(l, _)| l);
    let whole = flags(text.len(), spans(text).into_iter().chain(links));
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut from = 0;
    let stops = text.match_indices(['.', '!', '?']).map(|(at, _)| at);
    let stops = stops.filter_map(|at| {
        let rest = &text[at + 1..];
        let left = rest.trim_start_matches(['*', '_', ')', '"', '\'', '\u{201d}', '\u{2019}', '~']);
        if whole[at] || !left.starts_with(' ') {
            return None;
        }
        let word = low[..=at].rsplit([' ', '(', '*']).next()?;
        (!SHORT.contains(&word)).then(|| text.len() - left.len())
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

/// `source` as it is shown: without comments (GitHub hides them, a session's message has them:
/// `comments`), and with what a tag strikes out in `~~`. Code stays
/// as it is, and so does a comment that is never closed.
fn shown(source: &str, comments: bool) -> String {
    let mut out = String::new();
    let (mut fence, mut hidden, mut gone) = (None, false, false);
    // Up to here one may be hidden.
    let closed = source.rfind("-->").filter(|_| !comments).unwrap_or(0);
    let mut start = 0;
    for line in source.lines() {
        let begins = start;
        start += line.len() + 1;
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
        let mut kept = String::new();
        let mut from = 0;
        if hidden {
            from = line.find("-->").map_or(line.len(), |end| end + 3);
            hidden = !line.contains("-->");
        }
        let code = flags(line.len() - from, spans(&line[from..]));
        let mut opens = line.match_indices("<!--").map(|(at, _)| at);
        while let Some(at) = opens.find(|at| *at >= from && begins + at < closed) {
            if code[at - (line.len() - code.len())] {
                continue;
            }
            kept.push_str(&line[from..at]);
            let end = line[at + 4..].find("-->").map(|end| at + 4 + end + 3);
            hidden = end.is_none();
            from = end.unwrap_or(line.len());
        }
        kept.push_str(&line[from..]);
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
    let code = flags(line.len(), spans(line));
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
    for (at, _) in line.match_indices('<') {
        let is = |t: &str| {
            let tag = line.as_bytes().get(at..at + t.len());
            tag.is_some_and(|b| b.eq_ignore_ascii_case(t.as_bytes()))
        };
        let Some((_, opens)) = TAGS.iter().find(|(t, _)| is(t)) else {
            continue;
        };
        if at < from || code[at] {
            continue;
        }
        put(&line[from..at], *gone);
        from = line[at..].find('>').map_or(line.len(), |e| at + e + 1);
        *gone = *opens;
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
    /// Of [`Block::body`].
    marks: Marks,
    /// It has no words ([`wordless`]): what stands before or after something is beyond it.
    bare: bool,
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

    /// [`plain`], of what it says.
    fn read(&self) -> String {
        let body = self.body();
        match self.code() {
            true => seen_only(body).trim().to_owned(),
            false => self.marks.read(body, 0..body.len()),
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
        self.read().ends_with(':')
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
                    bare: false,
                    kind,
                    text: line.to_owned(),
                    deep,
                    marks: Marks::default(),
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
                bare: false,
                text: line.to_owned(),
                kind,
                deep,
                marks: Marks::default(),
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
            apart |= b.kind == Kind::Para && !b.bare && b.deep <= deep;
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

/// The next block above `n` that has words.
fn before(blocks: &[Block], n: usize) -> Option<usize> {
    (0..n).rev().find(|i| !blocks[*i].bare)
}

/// What stands over block `n`, whose list begins at `first`, and says what it is, the nearest first:
/// the items it is in, the line that leads it in, and its headings.
fn over(blocks: &[Block], n: usize, first: usize) -> Vec<&Block> {
    let mut out: Vec<&Block> = parents(blocks, n).into_iter().map(|i| &blocks[i]).collect();
    let me = &blocks[n];
    if !matches!(me.kind, Kind::Head(_)) {
        let lead = before(blocks, first).map(|i| &blocks[i]);
        // "Never do the following." leads a list in, too. Over a paragraph it only stands beside that.
        let bars = |b: &Block| {
            let said = b.read();
            let last = sentences(&said).pop().map(|r| said[r].to_owned());
            b.leads()
                || me.kind != Kind::Para
                    && last.is_some_and(|l| opens_with_no(&words(&l).join(" ")))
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
