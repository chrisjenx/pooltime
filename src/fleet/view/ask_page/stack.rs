//! One page in the browser goes on from question to question: those that wait on the assistant's page that it was
//! opened from, in their order there. Only the view picks the next one. The page can name no question but one that
//! it was already shown, and each has its own step: an answer names its step, and is taken for that one alone.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use serde_json::{json, Value};
use tokio::sync::watch;

use super::super::page::Key;
use super::{question, Is, Now, Of, Page, Pages};

/// One that waits under "Needs you" on an assistant's page.
#[derive(Clone, Debug, PartialEq)]
pub struct Waiting {
    /// `None` for what is no one question.
    pub key: Option<Key>,
    /// `None`: only the view can answer it.
    pub of: Option<Of>,
    pub title: String,
}

/// A page in the browser: its key's, and the questions that it was shown.
pub(super) struct Tab {
    pub file: PathBuf,
    /// The list of the assistant's page that it was opened from; without one it has its one question.
    pub list: Option<String>,
    /// Something is another: the page hears of it at once.
    pub turned: Arc<watch::Sender<()>>,
    /// The page that has the key.
    pub by: Mutex<Option<String>>,
    steps: Mutex<Steps>,
    /// One move at a time.
    moving: tokio::sync::Mutex<()>,
}

struct Steps {
    all: Vec<Step>,
    /// The one that is on the screen.
    at: usize,
    /// That was the last one.
    end: bool,
    /// Another one for each move.
    turn: u64,
    /// Not shown in their turn: the page can't answer them.
    only: Vec<(Key, String)>,
    /// Over before their turn.
    gone: HashSet<Key>,
    /// A second page came with the key.
    ended: bool,
}

struct Step {
    page: Arc<Page>,
    key: Option<Key>,
    skipped: bool,
}

/// What `of` is on an assistant's page.
fn key_of(of: &Of) -> Key {
    match of {
        Of::List { n, .. } => Key::Asked(*n),
        Of::Dialog {
            session, dialog, ..
        } => Key::Dialog(session.clone(), dialog.clone()),
        Of::Need { session, need } => Key::Need(session.clone(), need.clone()),
        Of::Board { session, .. } => Key::Session(session.clone()),
    }
}

impl Steps {
    /// Whether `key` had its turn.
    fn had(&self, key: &Key) -> bool {
        let shown = self.all.iter().any(|s| {
            let now = s.page.now();
            let is = now.it.as_ref().and_then(question::Loaded::key);
            s.key.as_ref() == Some(key) || is.is_some_and(|(_, k)| k == *key)
        });
        shown || self.gone.contains(key) || self.only.iter().any(|(k, _)| k == key)
    }

    /// Those of `all` that are still to be shown.
    fn left<'a>(&'a self, all: &'a [Waiting]) -> impl Iterator<Item = &'a Waiting> {
        all.iter()
            .filter(|w| w.of.is_some() && w.key.as_ref().is_some_and(|k| !self.had(k)))
    }

    /// Those beside the one on the screen that were left without an answer, and not by skipping: to change an
    /// earlier one, say.
    fn unanswered<'a>(&'a self, all: &'a [Waiting]) -> impl Iterator<Item = usize> + 'a {
        (self.all.iter().enumerate())
            .filter(move |(i, s)| {
                let n = s.page.now();
                let open = n.unanswered() && n.said.is_none();
                open && !s.skipped && *i != self.at && s.waits_in(&n, all).is_some()
            })
            .map(|(i, _)| i)
    }

    /// The answers that the page says something of, beside the one on the screen.
    fn lines(&self) -> Vec<Value> {
        let mut all = Vec::new();
        let mut arrived: Option<(Instant, Value)> = None;
        for (i, s) in self.all.iter().enumerate() {
            if i == self.at && !self.end {
                continue;
            }
            let n = s.page.now();
            let Some((said, at)) = &n.said else {
                continue;
            };
            let Some((state, back, change)) = n.line() else {
                continue;
            };
            let who = n.it.as_ref().map(|it| it.ask.who.as_str());
            let line = json!({"step": i, "who": who, "said": said, "state": state, "back": back, "change": change});
            match state {
                "sent" if arrived.as_ref().is_none_or(|(was, _)| at > was) => {
                    arrived = Some((*at, line));
                }
                "sent" => {}
                _ => all.push(line),
            }
        }
        arrived.into_iter().map(|(_, l)| l).chain(all).collect()
    }

    fn told(&self, all: &[Waiting]) -> Value {
        let stands = |key: &Option<Key>| all.iter().find(|w| w.key == *key);
        let skipped: Vec<Value> = (self.all.iter().enumerate())
            .filter(|(i, s)| s.skipped && (*i != self.at || self.end))
            .filter_map(|(i, s)| Some(json!({"step": i, "title": stands(&s.key)?.title})))
            .collect();
        let theirs = all.iter().filter(|w| w.of.is_none()).map(|w| &w.title);
        let found = (self.only.iter()).filter(|(k, _)| stands(&Some(k.clone())).is_some());
        // One that was shown, left, and takes no answer here any more.
        let shut = (self.all.iter().enumerate()).filter_map(|(i, s)| {
            let n = s.page.now();
            let left = i != self.at || self.end;
            let shut = left && !s.skipped && matches!(n.is, Is::OnlyThere(_));
            shut.then(|| s.waits_in(&n, all))
                .flatten()
                .map(|w| &w.title)
        });
        let only: Vec<&String> = theirs.chain(found.map(|(_, t)| t)).chain(shut).collect();
        let more = self.left(all).count() + self.unanswered(all).count();
        json!({"more": more, "lines": self.lines(), "end": self.end,
            "skipped": skipped, "only": only})
    }
}

impl Step {
    /// What of `all` this is, by the id that its dialog goes by now too.
    fn waits_in<'a>(&self, n: &Now, all: &'a [Waiting]) -> Option<&'a Waiting> {
        let is =
            n.it.as_ref()
                .and_then(question::Loaded::key)
                .map(|(_, k)| k);
        let its = |w: &&Waiting| w.key.is_some() && (w.key == self.key || w.key == is);
        all.iter().find(its)
    }
}

impl Now {
    /// Nothing answers it: not from here, nor from anywhere else.
    fn unanswered(&self) -> bool {
        let there = self.here.is_some() && self.takes_here();
        let had = self.it.as_ref().is_some_and(|i| i.ask.answer.is_some());
        self.is == Is::Open && (self.said.is_none() || self.failed) && !there && !had
    }

    /// How the answer that was given from here stands, for the line on a later question: its word, whether it
    /// can be taken back, and changed.
    fn line(&self) -> Option<(&'static str, bool, bool)> {
        if self.failed {
            return Some(("failed", false, false));
        }
        if self.unsure {
            return Some(("unsure", false, false));
        }
        let list = matches!(&self.it, Some(i) if matches!(i.to, question::To::List { .. }));
        let answered = matches!(&self.it, Some(i) if i.ask.answer.is_some());
        Some(match &self.is {
            Is::Sending => ("sending", false, false),
            Is::Waiting(_, back) => ("waiting", *back, false),
            Is::Sent => ("sent", false, list),
            Is::Open if answered => ("sent", false, true),
            Is::Answered(_) | Is::There(_) => ("sent", false, false),
            _ => return None,
        })
    }
}

impl Tab {
    pub fn new(file: PathBuf, list: Option<String>, of: Of) -> Arc<Tab> {
        let turned: Arc<watch::Sender<()>> = Arc::default();
        let key = Some(key_of(&of));
        let step = Step {
            page: Page::new(of, turned.clone()),
            key,
            skipped: false,
        };
        Arc::new(Tab {
            file,
            list,
            turned,
            by: Mutex::default(),
            steps: Mutex::new(Steps {
                all: vec![step],
                at: 0,
                end: false,
                turn: 0,
                only: Vec::new(),
                gone: HashSet::new(),
                ended: false,
            }),
            moving: tokio::sync::Mutex::default(),
        })
    }

    fn steps(&self) -> MutexGuard<'_, Steps> {
        self.steps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every question that it was shown.
    pub fn pages(&self) -> Vec<Arc<Page>> {
        self.steps().all.iter().map(|s| s.page.clone()).collect()
    }

    pub fn page(&self, step: usize) -> Option<Arc<Page>> {
        self.steps().all.get(step).map(|s| s.page.clone())
    }

    pub fn current(&self) -> Arc<Page> {
        let s = self.steps();
        s.all[s.at].page.clone()
    }

    /// The one on the screen, if that is `step`.
    pub fn on_screen(&self, step: usize) -> Option<Arc<Page>> {
        let s = self.steps();
        (s.at == step && !s.end).then(|| s.all[step].page.clone())
    }

    /// Nothing of it counts any more. Whether an answer may be out.
    pub fn end(&self) -> bool {
        let mut steps = self.steps();
        steps.ended = true;
        let mut sent = false;
        for s in &steps.all {
            let mut n = s.page.now();
            n.turn += 1;
            n.ended = true;
            sent |= matches!(n.is, Is::Sent | Is::Sending | Is::Waiting(_, false));
            n.is = Is::Over(String::new());
        }
        drop(steps);
        self.turned.send_replace(());
        sent
    }
}

impl Pages {
    /// What stands under "Needs you" on the assistant's page of `list`, as the view has it now.
    pub fn waiting(&self, list: &str, all: Vec<Waiting>) {
        let mut stacks = self.stacks();
        if stacks.get(list) == Some(&all) {
            return;
        }
        stacks.insert(list.to_owned(), all);
        drop(stacks);
        for tab in self.all().values() {
            if tab.list.as_deref() == Some(list) {
                tab.turned.send_replace(());
            }
        }
    }

    /// Whether a page is there that goes on to what else waits.
    pub fn goes_on(&self) -> bool {
        self.all().values().any(|t| t.list.is_some())
    }

    pub(super) fn stack(&self, list: &str) -> Vec<Waiting> {
        self.stacks().get(list).cloned().unwrap_or_default()
    }

    /// What `of` says of the question on the screen, with where that is among the others: both of one moment.
    pub(super) fn among(&self, tab: &Tab, of: impl FnOnce(&mut Now) -> Value) -> Value {
        let all = tab.list.as_ref().map(|l| self.stack(l));
        let steps = tab.steps();
        let (mut out, ours) = {
            let mut n = steps.all[steps.at].page.now();
            let ours = n.said.is_some() && !n.failed && !n.unsure;
            (of(&mut n), ours)
        };
        if let Some(all) = all {
            out["ours"] = json!(ours);
            out["step"] = json!(steps.at);
            out["turn"] = json!(steps.turn);
            out["stack"] = steps.told(&all);
        }
        out
    }

    /// Go from `step` to the next that waits; with `skip` without an answer.
    pub(super) async fn next(&self, tab: &Tab, step: usize, skip: bool) {
        let Some(list) = &tab.list else {
            return;
        };
        let _moving = tab.moving.lock().await;
        {
            let mut s = tab.steps();
            // A second press from the same screen finds another one there.
            if s.at != step || s.ended {
                return;
            }
            if !s.end {
                let n = s.all[step].page.now();
                let open = matches!(n.is, Is::Open | Is::OnlyThere(_));
                // Open and unanswered, it is left only by skipping it.
                let unanswered = n.unanswered();
                drop(n);
                if if skip { !open } else { unanswered } {
                    return;
                }
                s.all[step].skipped |= skip;
            }
        }
        loop {
            let all = self.stack(list);
            {
                let mut s = tab.steps();
                let back = s.unanswered(&all).next();
                if let Some(i) = back {
                    (s.at, s.end, s.turn) = (i, false, s.turn + 1);
                    let mut n = s.all[i].page.now();
                    (n.came_up, n.read_at) = (Some(Instant::now()), None);
                    break;
                }
            }
            let next = {
                let s = tab.steps();
                let w = s.left(&all).next();
                w.and_then(|w| Some((w.of.clone()?, w.key.clone()?, w.title.clone())))
            };
            let Some((of, key, title)) = next else {
                let mut s = tab.steps();
                (s.end, s.turn) = (true, s.turn + 1);
                break;
            };
            let page = Page::new(of, tab.turned.clone());
            // One that can't be read now comes up all the same, and is read again there.
            let _ = self.refresh(&page, &|| false).await;
            let is = page.now().is.clone();
            let mut s = tab.steps();
            if s.ended {
                return;
            }
            match is {
                Is::OnlyThere(_) => s.only.push((key, title)),
                Is::Over(_) | Is::Answered(_) | Is::There(_) => {
                    s.gone.insert(key);
                }
                _ => {
                    page.now().came_up = Some(Instant::now());
                    s.all.push(Step {
                        page,
                        key: Some(key),
                        skipped: false,
                    });
                    (s.at, s.end, s.turn) = (s.all.len() - 1, false, s.turn + 1);
                    break;
                }
            }
        }
        tab.turned.send_replace(());
    }

    /// Go from `step` back to `to`, which was shown before.
    pub(super) async fn show(&self, tab: &Tab, step: usize, to: usize) {
        let _moving = tab.moving.lock().await;
        let mut s = tab.steps();
        if tab.list.is_none() || s.at != step || s.ended || to >= s.all.len() {
            return;
        }
        (s.at, s.end, s.turn) = (to, false, s.turn + 1);
        s.all[to].skipped = false;
        let mut n = s.all[to].page.now();
        (n.came_up, n.read_at) = (Some(Instant::now()), None);
        drop(n);
        drop(s);
        tab.turned.send_replace(());
    }
}
