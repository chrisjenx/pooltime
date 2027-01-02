//! The question that a page shows: where it is read, and how its answer goes there. A page never says what
//! its owner was shown: that is what was read here.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use pooltime_plugin::Question;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;

use super::super::client::Client;
use super::super::links::Links;
use super::super::page::{self, Came, FromWeb, Key};
use crate::fleet::claude::belongs::{without_none_found, without_note};
use crate::fleet::claude::peek::redact;
use crate::fleet::claude::unwritten::is_stand_in;
use crate::fleet::dialog::{odd, DialogAnswer, Shown, ShownOption};
use crate::fleet::proto::{
    capability, server_capability, FleetSession, PastedImage, SessionInfo, Snapshot,
};
use crate::fleet::retry;

/// Which question a page is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Of {
    /// Question `n` of an assistant's list.
    List { list: String, n: u64 },
    /// The dialog that a session has open. `of`: the board and the question that led to it.
    Dialog {
        session: String,
        dialog: String,
        of: Option<(String, String)>,
    },
    /// What `session` waits for without a dialog.
    Need { session: String, need: page::Need },
    /// A question on the board of `session`; the first that is open where no id is given.
    Board { session: String, id: Option<String> },
}

/// What the page shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Ask {
    /// Another one whenever anything of it is.
    pub version: String,
    /// Who asks, as the fleet knows them.
    pub who: String,
    pub project: String,
    pub machine: String,
    /// Who wrote what stands before the question and suggests an answer, if that is another session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<By>,
    /// What was said before the question (Markdown).
    pub wrote: String,
    /// What the owner is to run in Terminal, as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Run>,
    pub pictures: Vec<Look>,
    pub questions: Vec<One>,
    /// The answer that a question of a list has by now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<Had>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Had {
    /// From 1.
    pub picked: Option<usize>,
    pub text: String,
    /// When it was given: the same one can be given again.
    #[serde(skip)]
    pub at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct By {
    pub who: String,
    pub project: String,
    pub machine: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Run {
    pub on: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Look {
    pub caption: String,
    /// Where the browser opens it, when it is no picture.
    pub link: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct One {
    pub text: String,
    /// What it says besides.
    pub more: String,
    pub several: bool,
    /// From 1.
    pub pick: Option<usize>,
    pub why: String,
    pub options: Vec<Choice>,
    /// A choice goes alone: words beside the yes to a plan would make it none.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub alone: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Choice {
    pub label: String,
    pub text: String,
}

/// Where a picture lies: machine, session and path.
pub type From = (String, String, String);

/// A question as it was read, and where its answer goes.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub ask: Ask,
    pub from: Vec<Option<From>>,
    pub to: To,
    /// The list and the question whose pictures the server keeps copies of.
    pub copies: Option<(String, u64)>,
    /// Of the list that it is on.
    pub rev: u64,
    /// The machine that gets the answer.
    machine: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum To {
    List {
        list: String,
        n: u64,
        shown: Value,
        labels: Vec<String>,
        /// The session that gets the pictures.
        assistant: Option<String>,
    },
    Dialog {
        session: String,
        dialog: String,
        questions: Vec<Question>,
    },
    /// The session, by the way that fits what it waits for.
    Need {
        asks: Box<page::Asks>,
        /// Its machine sees to it that an answer goes to what was shown.
        guarded: bool,
    },
    /// A message to the session whose board it is.
    Message {
        session: String,
        id: String,
        text: String,
        labels: Vec<String>,
    },
}

pub enum Read {
    Open(Box<Loaded>),
    /// It can be read here, and not answered; why.
    OnlyThere(Box<Loaded>, String),
    /// It has an answer that can't be changed here; whether its assistant has read that.
    Answered(Box<Loaded>, bool),
    /// It waits for nobody any more; why.
    Over(String),
}

/// One question's answer, as the page gives it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Given {
    /// From 1.
    pub picked: Vec<usize>,
    pub words: String,
    /// The ids of its pictures.
    pub pictures: Vec<String>,
}

/// A picture to go with an answer.
#[derive(Clone, Debug)]
pub struct Picture {
    pub ext: &'static str,
    pub bytes: bytes::Bytes,
}

const FOR_GOOD: &str = "This can't be undone.";
const NO_HOOK: &str = "Its session takes no answer from here right now.";
const CUT: &str = "Only its start is here: read all of it in its session, and answer there.";
const ONLY_THERE: &str = "It has more to it than this page can show: answer it in its session.";

/// `text` with a mark for each character that doesn't show or turns the text around.
pub fn visible(text: &str) -> String {
    let one = |c| match c {
        // It joins emoji, and hides nothing.
        '\u{200d}' => c,
        c if odd(c) => '\u{fffd}',
        c => c,
    };
    text.chars().map(one).collect()
}

fn session<'a>(snap: &'a Snapshot, id: &str) -> Option<&'a FleetSession> {
    let here = snap.sessions.iter().find(|s| s.info.is(id));
    here.or_else(|| snap.offline_sessions.iter().find(|s| s.info.is(id)))
}

fn asks(i: &SessionInfo, dialog: &str) -> bool {
    let mut its = [&i.dialog, &i.dialog_hook].into_iter();
    its.any(|d| d.as_deref() == Some(dialog))
}

fn has_board(snap: &Snapshot, id: &str) -> bool {
    session(snap, id).is_some_and(|s| s.info.board.is_some())
}

fn of_session(s: &FleetSession) -> Ask {
    Ask {
        who: visible(&s.info.name),
        project: visible(&s.info.project),
        machine: visible(&s.machine),
        ..Ask::default()
    }
}

impl Loaded {
    fn new(mut ask: Ask, pictures: Vec<(String, Option<From>)>, to: To, links: &Links) -> Loaded {
        let mut from = Vec::new();
        for (caption, its) in pictures.into_iter().take(12) {
            let name = |p: &str| p.rsplit('/').next().unwrap_or_default().to_owned();
            let caption = match (caption.trim().is_empty(), &its) {
                (true, Some((_, _, path))) => name(path),
                _ => caption,
            };
            // What is no picture on its session's machine opens in a tab of its own.
            // No machine: the session is gone, and only a copy of it is left.
            let link = its.as_ref().filter(|(m, ..)| {
                !m.is_empty() || { its.as_ref().is_some_and(|(.., p)| p.contains("://")) }
            });
            let link = link.and_then(|(m, s, p)| {
                if p.contains("://") {
                    return Some(p.clone()).filter(|p| p.starts_with("https://"));
                }
                let file = page::picture_kind(p).is_none();
                let at = links.target(m, s, "").filter(|_| file)?;
                match p.starts_with('~') {
                    true => Some(super::super::links::address(p, &at)?.0),
                    false => at.url(p.as_bytes(), None),
                }
            });
            ask.pictures.push(Look {
                caption: visible(&caption),
                link,
            });
            from.push(its);
        }
        let mut hash = sha2::Sha256::new();
        // The port of a link may change, and so may the machine of a session that moves: neither is
        // anything that is asked.
        let looks = ask.pictures.iter().zip(&from);
        // A list's question says itself which pictures it was asked with, whatever became of their session.
        let list = matches!(to, To::List { .. });
        let looks: Vec<_> = looks
            .map(|(p, f)| {
                let f = f.as_ref().filter(|_| !list);
                (&p.caption, f.map(|(_, s, path)| (s, path)))
            })
            .collect();
        let by = ask.by.as_ref().map(|b| &b.who);
        // Sent over another answer than the one that was shown, this one would replace it unseen.
        let had = ask.answer.as_ref().map(|a| (a.picked, &a.text));
        let all = json!([ask.who, by, ask.wrote, ask.run, looks, ask.questions, had]);
        hash.update(all.to_string());
        hash.update(match &to {
            // A dialog may get its real id meanwhile. Another one with the same words is over by its id.
            To::Dialog {
                session, questions, ..
            } => format!("{session:?} {questions:?}"),
            to => format!("{to:?}"),
        });
        ask.version = hex::encode(hash.finalize());
        Loaded {
            machine: ask.machine.clone(),
            ask,
            from,
            to,
            copies: None,
            rev: 0,
        }
    }
}

/// What `s` said that belongs to the questions of its dialog, once each: the text, and its pictures and files.
fn belonging(
    s: &FleetSession,
    all: &[pooltime_plugin::Belongs],
) -> (String, Vec<(String, Option<From>)>) {
    let mut said: Vec<String> = Vec::new();
    let mut shown: Vec<(String, Option<From>)> = Vec::new();
    for b in all {
        let text = visible(&b.said);
        // One message may belong to two questions, with the note on the pictures of only one.
        let same = |had: &&mut String| without_note(had) == without_note(&text);
        match said.iter_mut().find(same) {
            Some(had) if had.len() < text.len() => *had = text,
            Some(_) => {}
            None if text.trim().is_empty() => {}
            None => said.push(text),
        }
        for f in &b.shown {
            let from = Some((
                s.machine.clone(),
                s.info.session_id.clone(),
                f.target.clone(),
            ));
            if shown.iter().all(|(_, have)| *have != from) {
                shown.push((f.label.clone(), from));
            }
        }
    }
    let pictured = shown.iter().any(|(_, f)| {
        f.as_ref()
            .is_some_and(|(.., p)| page::picture_kind(p).is_some())
    });
    // One question's pictures are there, so nothing says above them that none was found.
    if pictured {
        for s in &mut said {
            *s = without_none_found(s).to_owned();
        }
        said.retain(|s| !s.trim().is_empty());
    }
    (said.join("\n\n"), shown)
}

/// Whether `of` is a dialog that its session doesn't have open any more, by `snap`.
pub fn is_over(snap: &Snapshot, of: &To) -> bool {
    match of {
        To::Dialog {
            session, dialog, ..
        } => self::session(snap, session).is_none_or(|s| !asks(&s.info, dialog)),
        To::Need { asks, .. } => {
            let s = self::session(snap, asks.session());
            s.is_none_or(|s| !asks.need().is_some_and(|n| n.stands(&s.info)))
        }
        _ => false,
    }
}

/// Read what `of` asks now, with the fleet's sessions as they are `listed`, else as the server says. An
/// error is one that may pass.
pub async fn read(
    client: &Client,
    links: &Links,
    listed: Option<Arc<Snapshot>>,
    of: &mut Of,
) -> anyhow::Result<Read> {
    let snap = match listed {
        Some(s) => s,
        None => Arc::new(client.snapshot().await?),
    };
    let snap = &*snap;
    match of.clone() {
        Of::List { list, n } => list_question(client, links, snap, list, n).await,
        Of::Dialog {
            session,
            dialog,
            of: board,
        } => {
            // One that can't be read just now is no board that is gone. A dialog that is over is that without it.
            let asked = self::session(snap, &session)
                .is_some_and(|s| is_stand_in(&dialog) || asks(&s.info, &dialog));
            let its = match board.as_ref().filter(|(s, _)| asked && has_board(snap, s)) {
                Some((s, id)) => Some(board_question(client, snap, s, Some(id)).await?),
                None => None,
            };
            let on_board = its.and_then(|(b, q)| Some((b, q?)));
            let (read, id) =
                dialog_question(client, links, snap, &session, &dialog, on_board).await?;
            *of = Of::Dialog {
                session,
                dialog: id,
                of: board,
            };
            Ok(read)
        }
        Of::Need { session, need } => need_question(client, links, snap, &session, &need).await,
        Of::Board { session: s, id } => {
            let (board, q) = board_question(client, snap, &s, id.as_deref()).await?;
            let Some(q) = q else {
                return Ok(Read::Over("It is not on the list any more.".into()));
            };
            // From here on it is this one, whatever comes up before it.
            let Some(id) = q.id.clone() else {
                return Ok(on_board(links, snap, board, q));
            };
            *of = Of::Board {
                session: s.clone(),
                id: Some(id.clone()),
            };
            if q.state.as_deref().is_some_and(|s| s != "open") {
                let said = q.answer.as_deref().map(visible);
                return Ok(Read::Over(match said {
                    Some(a) => format!("It was answered: “{a}”."),
                    None => "It was answered already.".into(),
                }));
            }
            if let Some((asker, dialog)) = board.dialog_of(&q, snap, &s) {
                let on_board = Some((board, q));
                let (read, dialog) =
                    dialog_question(client, links, snap, &asker, &dialog, on_board).await?;
                *of = Of::Dialog {
                    session: asker,
                    dialog,
                    of: Some((s, id)),
                };
                return Ok(read);
            }
            Ok(on_board(links, snap, board, q))
        }
    }
}

async fn list_question(
    client: &Client,
    links: &Links,
    snap: &Snapshot,
    list: String,
    n: u64,
) -> anyhow::Result<Read> {
    let got = client.list(&list).await?;
    let read = page::Read::of(&got, 0).map_err(|e| anyhow::anyhow!(e.why))?;
    let Some(q) = read.whole.questions.get(&n) else {
        return Ok(Read::Over("It is not on the list any more.".into()));
    };
    if q.settled_at.is_some() {
        let why = q.settled.as_deref().map(visible);
        return Ok(Read::Over(match why {
            Some(w) => format!("Your assistant took it back: {w}"),
            None => "Your assistant took it back.".into(),
        }));
    }
    let assistant = read.whole.about.assistant.as_deref();
    let own = assistant.and_then(|id| session(snap, id));
    let mut ask = own.map(of_session).unwrap_or_default();
    if ask.who.is_empty() {
        ask.who = visible(&read.title());
    }
    ask.project = visible(&read.project);
    ask.wrote = visible(&q.detail);
    if let Some(run) = &q.run {
        ask.run = Some(Run {
            on: visible(&run.on),
            text: visible(&run.text),
        });
    }
    let option = |o: &crate::fleet::list::Choice| Choice {
        label: visible(&o.label),
        text: visible(&o.text),
    };
    ask.questions = vec![One {
        text: visible(&q.text),
        pick: q.pick,
        why: visible(&q.why),
        options: q.options.iter().map(option).collect(),
        ..One::default()
    }];
    ask.answer = q.answer.as_ref().map(|a| Had {
        picked: a.picked,
        text: visible(&read.whole.answered(q).unwrap_or_default()),
        at: a.at,
    });
    let (fixed, answered) = (q.for_good || q.taken(), ask.answer.is_some());
    let capabilities = &snap.server_capabilities;
    let copies = capabilities
        .iter()
        .any(|c| c == server_capability::QUESTION_PICTURES);
    let pictures = q.pictures.iter().map(|p| {
        let its = p.session.as_deref().or(assistant);
        let s = its.and_then(|id| session(snap, id));
        let from = s.map(|s| (s.machine.clone(), s.info.session_id.clone(), p.path.clone()));
        let gone = its.filter(|_| copies && from.is_none());
        let from = from.or_else(|| gone.map(|id| (String::new(), id.to_owned(), p.path.clone())));
        (p.caption.clone(), from)
    });
    let copies = copies.then(|| (list.clone(), n));
    let to = To::List {
        list,
        n,
        shown: q.asks(),
        labels: q.options.iter().map(|o| o.label.clone()).collect(),
        assistant: own.map(|s| s.info.session_id.clone()),
    };
    let it = Box::new(Loaded {
        rev: read.rev,
        copies,
        ..Loaded::new(ask, pictures.collect(), to, links)
    });
    Ok(match (fixed, answered) {
        (true, true) => Read::Answered(it, q.taken()),
        (true, false) => Read::OnlyThere(it, FOR_GOOD.into()),
        (false, _) => Read::Open(it),
    })
}

/// What `need` of the session `id` is, with what that wrote.
async fn need_question(
    client: &Client,
    links: &Links,
    snap: &Snapshot,
    id: &str,
    need: &page::Need,
) -> anyhow::Result<Read> {
    let over = |why: &str| Ok(Read::Over(why.to_owned()));
    let Some(s) = session(snap, id) else {
        return over("Its session is gone.");
    };
    if !need.stands(&s.info) {
        return over("It was answered in its session, or isn't needed any more.");
    }
    let peek = match need {
        page::Need::Plan(_) if !page::is_cut(s, need) => None,
        _ => Some(client.peek_shown(&s.info.session_id).await?),
    };
    let Some(asks) = page::need_asks(snap, s, need, peek.as_ref()) else {
        return over("It isn't needed any more.");
    };
    let mut ask = of_session(s);
    let q = asks.question();
    let (said, shown) = belonging(
        s,
        asks.belongs().map(std::slice::from_ref).unwrap_or_default(),
    );
    let text = match need {
        page::Need::Plan(_) => format!("{} has a plan for you to approve", s.info.name),
        _ if q.text.is_empty() => "What do you answer?".to_owned(),
        _ => page::label(&q.text),
    };
    // A plan is what there is to read first.
    ask.wrote = if said.is_empty() {
        q.detail.clone()
    } else {
        said
    };
    ask.questions = vec![One {
        text: visible(&text),
        options: (q.options.iter())
            .map(|o| Choice {
                label: visible(&o.label),
                text: String::new(),
            })
            .collect(),
        alone: matches!(need, page::Need::Plan(_)),
        ..One::default()
    }];
    let cut = asks.cut.then(|| CUT.to_owned());
    let why = asks.why_not().map(|w| w.says(false)).or(cut);
    let to = To::Need {
        guarded: page::guards(snap, s),
        asks: Box::new(asks),
    };
    let it = Box::new(Loaded::new(ask, shown, to, links));
    Ok(match why {
        Some(why) => Read::OnlyThere(it, why),
        None => Read::Open(it),
    })
}

/// The dialog `id` of the session `asker`, and the id it goes by now.
async fn dialog_question(
    client: &Client,
    links: &Links,
    snap: &Snapshot,
    asker: &str,
    id: &str,
    on_board: Option<(Board, BoardQuestion)>,
) -> anyhow::Result<(Read, String)> {
    let over = |why: &str| Ok((Read::Over(why.to_owned()), id.to_owned()));
    let Some(s) = session(snap, asker) else {
        return over("Its session is gone.");
    };
    let mut id = id.to_owned();
    if !asks(&s.info, &id) {
        // Its call was written meanwhile; the words are compared wherever it goes.
        match s
            .info
            .dialog
            .as_ref()
            .filter(|d| is_stand_in(&id) && !is_stand_in(d))
        {
            Some(new) => id.clone_from(new),
            None => return over("It was answered in its session, or isn't needed any more."),
        }
    }
    let mut ask = of_session(s);
    let boards = on_board.as_ref().and_then(|(b, _)| session(snap, &b.at.1));
    ask.by = boards.map(|b| {
        let b = of_session(b);
        By {
            who: b.who,
            project: b.project,
            machine: b.machine,
        }
    });
    // A board has what belongs to its question; else the session's machine says it.
    let known = s.info.question.clone().filter(|q| q.tool_use_id == id);
    let (questions, pictures) = match (&on_board, known) {
        (Some((b, q)), Some(open)) => {
            ask.wrote = visible(q.detail.as_deref().unwrap_or_default());
            (open.questions, b.pictures(q))
        }
        (on_board, _) => {
            let (_, peek) = client.peek(&s.info.session_id, Some(0)).await?;
            let open = peek.question.filter(|q| q.tool_use_id == id);
            let open = open.context("its session doesn't show it yet")?;
            let (said, shown) = belonging(s, &peek.belongs);
            match on_board {
                Some((b, q)) => {
                    ask.wrote = visible(q.detail.as_deref().unwrap_or_default());
                    (open.questions, b.pictures(q))
                }
                None => {
                    ask.wrote = said;
                    (open.questions, shown)
                }
            }
        }
    };
    ask.questions = (questions.iter())
        .map(|q| {
            let (text, more) = page::title_of(&q.question);
            // What the board's session would take, where it stands for just this question.
            let its = on_board.as_ref().map(|(b, _)| b);
            let its = its.and_then(|b| {
                let mut same = b.questions.iter().filter(|x| {
                    let from = x.from.as_ref().and_then(|f| f.session.as_deref());
                    x.text.as_deref() == Some(&q.question) && from.is_some_and(|f| s.info.is(f))
                });
                same.next().filter(|_| same.next().is_none())
            });
            let pick = its.and_then(|x| {
                let label = &x.options.iter().find(|o| o.pick)?.label;
                let at = q.options.iter().position(|o| o.label == *label)?;
                Some(at + 1)
            });
            let option = |o: &pooltime_plugin::QuestionOption| Choice {
                label: visible(&o.label),
                text: visible(o.description.as_deref().unwrap_or_default()),
            };
            One {
                text: visible(&text),
                more: visible(&more),
                several: q.multi_select,
                pick,
                why: visible(its.and_then(|x| x.why.as_deref()).unwrap_or_default()),
                options: q.options.iter().map(option).collect(),
                alone: false,
            }
        })
        .collect();
    let asks = page::Asks::new(asker, questions.clone(), true);
    let machine = snap.machines.iter().find(|m| m.name == s.machine);
    let can = |all: &[String], c: &str| all.iter().any(|x| x == c);
    let compares = can(&snap.server_capabilities, server_capability::REPLY_AS_SHOWN);
    let able = machine.is_some_and(|m| can(&m.capabilities, capability::SHOWN_ANSWERS));
    let hook = s.info.dialog_hook.as_deref() == Some(&id);
    let to = To::Dialog {
        session: s.info.session_id.clone(),
        dialog: id.clone(),
        questions,
    };
    let it = Box::new(Loaded::new(ask, pictures, to, links));
    // One whose machine is away waits for that.
    let away = s.offline_since.is_some() || s.info.moving.is_some();
    let read = match (asks.takes(), compares && (away || able && hook)) {
        (false, _) => Read::OnlyThere(it, ONLY_THERE.into()),
        (true, false) => Read::OnlyThere(it, NO_HOOK.into()),
        (true, true) => Read::Open(it),
    };
    Ok((read, id))
}

/// `board.json`, as far as a page needs it (docs/fleet.md, "A session's board"). All of it is its session's word.
#[derive(Clone, Debug, Default)]
pub struct Board {
    questions: Vec<BoardQuestion>,
    covers: Vec<(String, String)>,
    /// Its session's machine and id.
    at: (String, String),
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct BoardQuestion {
    id: Option<String>,
    text: Option<String>,
    detail: Option<String>,
    why: Option<String>,
    from: Option<Asker>,
    state: Option<String>,
    options: Vec<BoardOption>,
    pictures: Vec<BoardPicture>,
    page: Option<String>,
    answer: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Asker {
    session: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct BoardOption {
    label: String,
    pick: bool,
    description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct BoardPicture {
    path: String,
    caption: Option<String>,
}

impl Board {
    pub fn of(bytes: &[u8], at: (String, String)) -> anyhow::Result<Board> {
        let v: Value = serde_json::from_slice(bytes).context("its list can't be read")?;
        anyhow::ensure!(v["v"] == 1, "its list is made for a newer pooltime");
        let all = |k: &str| v[k].as_array().cloned().unwrap_or_default();
        let questions = all("questions").into_iter();
        let questions = questions.filter_map(|q| serde_json::from_value::<BoardQuestion>(q).ok());
        let cover = |c: Value| {
            let of = |k: &str| c[k].as_str().map(str::to_owned);
            of("session").zip(of("dialog"))
        };
        Ok(Board {
            questions: questions.filter(|q| q.text.is_some()).collect(),
            covers: all("covers").into_iter().filter_map(cover).collect(),
            at,
        })
    }

    /// The question that names `path` as its page, if just one does.
    pub fn with_page(&self, path: &str) -> Option<String> {
        let mut its = self
            .questions
            .iter()
            .filter(|q| q.page.as_deref() == Some(path));
        its.next().filter(|_| its.next().is_none())?.id.clone()
    }

    fn pictures(&self, q: &BoardQuestion) -> Vec<(String, Option<From>)> {
        let one = |p: &BoardPicture| {
            let from = (self.at.0.clone(), self.at.1.clone(), p.path.clone());
            (p.caption.clone().unwrap_or_default(), Some(from))
        };
        q.pictures.iter().map(one).collect()
    }

    /// The dialog that `q` stands for: of a session in the profile of `own`, whose board this is.
    fn dialog_of(&self, q: &BoardQuestion, snap: &Snapshot, own: &str) -> Option<(String, String)> {
        let asker = session(snap, q.from.as_ref()?.session.as_deref()?)?;
        if asker.info.profile != session(snap, own)?.info.profile {
            return None;
        }
        let its = self.covers.iter().filter(|(s, _)| asker.info.is(s));
        let mut its: Vec<&String> = its.map(|(_, d)| d).collect();
        its.dedup();
        match its[..] {
            [d] => Some((asker.info.session_id.clone(), d.clone())),
            _ => None,
        }
    }
}

/// The board of session `s`, and question `id` on it, else its first open one.
async fn board_question(
    client: &Client,
    snap: &Snapshot,
    s: &str,
    id: Option<&str>,
) -> anyhow::Result<(Board, Option<BoardQuestion>)> {
    let s = session(snap, s).context("its session is gone")?;
    let board = s
        .info
        .board
        .as_ref()
        .context("its session has no list now")?;
    let (bytes, _) = client
        .file(&s.machine, &board.path, Some(&s.info.session_id))
        .await?;
    let board = Board::of(&bytes, (s.machine.clone(), s.info.session_id.clone()))?;
    let q = board.questions.iter().find(|q| match id {
        Some(id) => q.id.as_deref() == Some(id),
        None => q.state.as_deref().is_none_or(|s| s == "open"),
    });
    let q = q.cloned();
    Ok((board, q))
}

/// A question whose answer goes as a message to the session whose board it is on.
fn on_board(links: &Links, snap: &Snapshot, board: Board, q: BoardQuestion) -> Read {
    let Some(s) = session(snap, &board.at.1) else {
        return Read::Over("Its session is gone.".into());
    };
    let text = q.text.clone().unwrap_or_default();
    let mut ask = of_session(s);
    ask.wrote = visible(q.detail.as_deref().unwrap_or_default());
    let option = |o: &BoardOption| Choice {
        label: visible(&o.label),
        text: visible(o.description.as_deref().unwrap_or_default()),
    };
    ask.questions = vec![One {
        text: visible(&text),
        pick: q.options.iter().position(|o| o.pick).map(|i| i + 1),
        why: visible(q.why.as_deref().unwrap_or_default()),
        options: q.options.iter().map(option).collect(),
        ..One::default()
    }];
    // It stands at the start of a message of the owner's.
    let id = q.id.clone().unwrap_or_default();
    let plain = (1..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric());
    let to = To::Message {
        session: s.info.session_id.clone(),
        id,
        text: ask.questions[0].text.clone(),
        labels: ask.questions[0]
            .options
            .iter()
            .map(|o| o.label.clone())
            .collect(),
    };
    let can = |all: &[String], c: &str| all.iter().any(|x| x == c);
    let machine = snap.machines.iter().find(|m| m.name == s.machine);
    let once = can(&snap.server_capabilities, server_capability::REPLY_ONCE)
        && machine.is_none_or(|m| can(&m.capabilities, capability::REPLY_ONCE));
    let it = Box::new(Loaded::new(ask, board.pictures(&q), to, links));
    match plain && once {
        true => Read::Open(it),
        false => Read::OnlyThere(it, "It can't be answered from here.".into()),
    }
}

/// An answer on its way: what is the same however often it is tried.
#[derive(Debug)]
pub struct Way {
    send_id: String,
    /// Since when it may have arrived.
    pub tried: Option<Instant>,
    /// Where each picture landed, and on which machine.
    landed: Vec<Option<(String, String)>>,
}

impl Way {
    pub fn new(pictures: usize) -> Way {
        Way {
            send_id: crate::util::random_hex(16),
            tried: None,
            landed: vec![None; pictures],
        }
    }
}

/// `given` as one text, the option first: with words or pictures added it never counts as the option alone.
fn as_words(labels: &[String], given: &Given, tags: &[String]) -> String {
    let picked = given
        .picked
        .iter()
        .filter_map(|n| labels.get(n.checked_sub(1)?));
    let picked: Vec<&str> = picked.map(String::as_str).collect();
    let mut out = picked.join(", ");
    let words = given.words.trim();
    if !words.is_empty() {
        out += if out.is_empty() { "" } else { " — " };
        out += words;
    }
    for t in tags {
        out += if out.is_empty() { "" } else { "\n" };
        out += t;
    }
    out
}

impl Loaded {
    /// What it is on the view's own page, with the list that it is on. `None` for a board's.
    pub fn key(&self) -> Option<(Option<&str>, Key)> {
        match &self.to {
            To::List { list, n, .. } => Some((Some(list), Key::Asked(*n))),
            To::Dialog {
                session, dialog, ..
            } => Some((None, Key::Dialog(session.clone(), dialog.clone()))),
            To::Need { asks, .. } => {
                let need = asks.need()?.clone();
                Some((None, Key::Need(asks.session().to_owned(), need)))
            }
            To::Message { .. } => None,
        }
    }

    /// Why `given` is no answer to this.
    pub fn refuses(&self, given: &[Given]) -> Option<&'static str> {
        let all = &self.ask.questions;
        if given.len() != all.len() {
            return Some("Every question needs an answer.");
        }
        for (g, q) in given.iter().zip(all) {
            let known = |n: &usize| (1..=q.options.len()).contains(n);
            let mut seen = std::collections::HashSet::new();
            if !g.picked.iter().all(|n| known(n) && seen.insert(n))
                || (g.picked.len() > 1 && !q.several)
            {
                return Some("That is none of its choices.");
            }
            if g.picked.is_empty() && g.words.trim().is_empty() && g.pictures.is_empty() {
                return Some("Every question needs an answer.");
            }
        }
        let long = given.iter().map(|g| g.words.len()).sum::<usize>() > 48 << 10;
        long.then_some("That is too long: at most 48 KB.")
    }

    /// The session that gets the pictures as files.
    fn takes_files(&self) -> Option<&str> {
        match &self.to {
            To::List { assistant, .. } => assistant.as_deref(),
            To::Dialog { session, .. } => Some(session),
            To::Need { asks, .. } => Some(asks.session()),
            To::Message { .. } => None,
        }
    }

    /// Bring the pictures to the machine of the session that gets the answer.
    pub async fn bring(
        &self,
        client: &Client,
        pictures: &[Picture],
        way: &mut Way,
    ) -> Result<(), Came> {
        if pictures.is_empty() || matches!(self.to, To::Message { .. }) {
            return Ok(());
        }
        let Some(session) = self.takes_files() else {
            return Err(Came::Refused(
                "its assistant isn't there to take pictures".into(),
            ));
        };
        for (n, p) in pictures.iter().enumerate() {
            if way.landed[n]
                .as_ref()
                .is_some_and(|(m, _)| *m == self.machine)
            {
                continue;
            }
            // The browser's name for it goes nowhere.
            let name = format!("answer-{}.{}", n + 1, p.ext);
            let path = client.upload(session, &name, &p.bytes).await;
            let path = path.map_err(|e| match retry::refused(&e) {
                Some(r) if matches!(r.status.as_u16(), 400 | 403 | 409 | 413 | 422) => {
                    Came::Refused(format!("the pictures can't go there: {}", r.message))
                }
                _ => Came::Later { maybe: false },
            })?;
            way.landed[n] = Some((self.machine.clone(), path));
        }
        Ok(())
    }

    /// What stands in an answer's words for its pictures, for each question: where they are by now.
    fn tags(given: &[Given], way: &Way) -> Vec<Vec<String>> {
        let mut n = 0;
        (given.iter())
            .map(|g| {
                let one = |_: &String| {
                    n += 1;
                    match &way.landed[n - 1] {
                        Some((_, path)) => format!("[Image #{n}: {path}]"),
                        None => format!("[Image #{n}]"),
                    }
                };
                g.pictures.iter().map(one).collect()
            })
            .collect()
    }

    /// The answer as the view's own page keeps one on its way. `None` for a board's question, which that
    /// page doesn't have.
    pub fn answer(&self, given: &[Given], way: &Way) -> Option<FromWeb> {
        let tags = Self::tags(given, way);
        let plain = |g: &Given| g.words.trim().is_empty() && g.pictures.is_empty();
        match &self.to {
            To::List {
                list, n, labels, ..
            } => {
                let g = &given[0];
                let picked = g.picked.first().copied().filter(|_| plain(g));
                Some(FromWeb {
                    id: way.send_id.clone(),
                    list: Some(list.clone()),
                    key: Key::Asked(*n),
                    words: picked.is_none().then(|| as_words(labels, g, &tags[0])),
                    picked,
                    reply: None,
                    questions: Vec::new(),
                })
            }
            To::Dialog {
                session,
                dialog,
                questions,
            } => {
                let answer = |((g, q), tags): ((&Given, &Question), &Vec<String>)| {
                    let labels: Vec<String> = q.options.iter().map(|o| o.label.clone()).collect();
                    let picked = g.picked.iter().map(|n| labels[n - 1].clone()).collect();
                    let (picked, words) = match (plain(g), q.multi_select) {
                        (true, _) => (picked, None),
                        // Several can be picked, and words stand beside them there.
                        (false, true) => {
                            let own = Given {
                                picked: Vec::new(),
                                ..g.clone()
                            };
                            (picked, Some(as_words(&labels, &own, tags)))
                        }
                        (false, false) => (Vec::new(), Some(as_words(&labels, g, tags))),
                    };
                    DialogAnswer {
                        question: q.question.clone(),
                        picked,
                        words,
                        note: None,
                    }
                };
                let answers: Vec<_> = given.iter().zip(questions).zip(&tags).map(answer).collect();
                let said = answers.iter().map(|a: &DialogAnswer| {
                    let all = a.picked.iter().chain(&a.words).map(String::as_str);
                    all.collect::<Vec<_>>().join(", ")
                });
                let text = said.collect::<Vec<_>>().join("; ");
                let option = |o: &pooltime_plugin::QuestionOption| ShownOption {
                    label: o.label.clone(),
                    description: o.description.clone(),
                };
                let shown = |q: &Question| Shown {
                    question: q.question.clone(),
                    multi_select: q.multi_select,
                    options: q.options.iter().map(option).collect(),
                };
                let reply = page::Reply {
                    session: session.clone(),
                    dialog: dialog.clone(),
                    way: page::Way::Dialog,
                    send_id: way.send_id.clone(),
                    answers,
                    shown: questions.iter().map(shown).collect(),
                    text,
                };
                Some(FromWeb {
                    id: way.send_id.clone(),
                    list: None,
                    key: Key::Dialog(session.clone(), dialog.clone()),
                    picked: None,
                    words: None,
                    reply: Some(reply),
                    questions: questions.clone(),
                })
            }
            To::Need { asks, guarded } => {
                let (key, g) = (self.key()?.1, &given[0]);
                let labels: Vec<String> = (asks.question().options.into_iter())
                    .map(|o| o.label)
                    .collect();
                // The yes to a plan goes alone, and is never made a no.
                if matches!(asks.need()?, page::Need::Plan(_)) && !g.picked.is_empty() && !plain(g)
                {
                    return None;
                }
                let mut asks = (**asks).clone();
                let questions = asks.questions().to_vec();
                let own = || as_words(&labels, g, &tags[0]);
                let words = (!plain(g)).then(own);
                let picked = match words {
                    None => g.picked.clone(),
                    Some(_) => Vec::new(),
                };
                asks.give(page::Given { picked, words }, String::new());
                let mut reply = asks.reply_to(*guarded)?;
                reply.send_id.clone_from(&way.send_id);
                Some(FromWeb {
                    id: way.send_id.clone(),
                    list: None,
                    key,
                    picked: None,
                    words: None,
                    reply: Some(reply),
                    questions,
                })
            }
            To::Message { .. } => None,
        }
    }

    /// Whether the answer that the list has is this one.
    pub fn is_answer(&self, given: &[Given], way: &Way, had: &Had) -> bool {
        let Some(a) = self.answer(given, way) else {
            return false;
        };
        // The server keeps no secret that is in an answer.
        let words = a.words.map(|w| visible(redact(&w).trim()));
        words.map_or(a.picked == had.picked, |w| {
            had.picked.is_none() && had.text == w
        })
    }

    /// Hand the answer over, once. Every picture is there by now ([`Loaded::bring`]). The `rev` of the list
    /// that has it, for a question on one.
    pub async fn send(
        &self,
        client: &Client,
        given: &[Given],
        pictures: &[Picture],
        way: &Way,
    ) -> Result<u64, Came> {
        let tried: Option<Duration> = way.tried.map(|t| t.elapsed());
        let not_here = || Came::Refused("it can't be answered from here".into());
        let answer = self.answer(given, way);
        match &self.to {
            To::List { list, n, shown, .. } => {
                let a = answer.ok_or_else(not_here)?;
                let body = json!({"shown": shown, "picked": a.picked, "words": a.words});
                let got = client.list_answered(list, *n, body).await;
                got.map_err(|e| match page::not_taken(&e) {
                    Some(why) => Came::Refused(why),
                    None => Came::Later { maybe: true },
                })
            }
            To::Dialog { .. } | To::Need { .. } => {
                let reply = answer.and_then(|a| a.reply);
                let alone = self.ask.questions.iter().any(|q| q.alone);
                let reply = reply.ok_or_else(|| match alone {
                    true => Came::Refused(
                        "the yes to a plan goes alone, without words or pictures".into(),
                    ),
                    false => not_here(),
                })?;
                let got = client.answer_session(&reply, tried).await;
                got.map(|()| 0).map_err(|e| page::came(&e))
            }
            To::Message {
                session,
                id,
                text,
                labels,
            } => {
                let said = as_words(labels, &given[0], &Self::tags(given, way)[0]);
                // The number alone could come to mean something else.
                let text = format!("{id}: {said}\n\n(To the question: “{text}”)");
                use base64::Engine;
                let image = |(i, p): (usize, &Picture)| PastedImage {
                    id: i as u32 + 1,
                    ext: p.ext.into(),
                    data: base64::engine::general_purpose::STANDARD.encode(&p.bytes),
                };
                let images: Vec<_> = pictures.iter().enumerate().map(image).collect();
                let got = client.reply_once((session, None), &text, &images, &way.send_id, tried);
                match got.await {
                    Ok(None) => Ok(0),
                    Ok(Some(why)) => Err(Came::Refused(why)),
                    Err(e) => Err(page::came(&e)),
                }
            }
        }
    }
}
