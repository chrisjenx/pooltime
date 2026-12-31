//! What the owner typed in the sessions of a project that has a list, and their answers in question
//! dialogs, each noted once: as the machines read it ([`crate::fleet::words`]), or as the server itself
//! saw it pressed.
//!
//! **Once.** The id of each row that was heard stays as long as the list, also when its words are gone
//! or were never the owner's ([`TABLES`]' `list_heard`). A conversation that moved, was resumed or forked
//! has the same rows, and is read again without harm.
//!
//! **Only theirs.** What a program sends through pooltime looks typed in the conversation. All of it
//! passes the server, so that notes a fingerprint before it goes ([`ListStore::told`]), and the row that
//! has the words is then no message of the owner's. Words that say the same twice are told apart by
//! number only: which of the two rows was whose makes no difference to what is kept.

use std::collections::BTreeMap;

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Map;
use sha2::{Digest, Sha256};

use super::{Head, ListError, ListStore, DAY};
use crate::fleet::claude::arrived::letters;
use crate::fleet::claude::peek::redact;
use crate::fleet::claude::typed::{as_command, cut, shape};
use crate::fleet::list::{Message, Source, MAX_TEXT};
use crate::fleet::proto::SessionInfo;
use crate::fleet::words::{Start, Typed, Wanted, MAX_RAW};

pub(super) const TABLES: &str = "
    CREATE TABLE IF NOT EXISTS list_sessions (
        session TEXT NOT NULL,
        machine TEXT NOT NULL,
        list TEXT NOT NULL,
        name TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY (session, machine)
    );
    CREATE TABLE IF NOT EXISTS list_heard (
        list TEXT NOT NULL,
        key TEXT NOT NULL,
        n INTEGER,
        PRIMARY KEY (list, key)
    );
    CREATE TABLE IF NOT EXISTS list_told (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        session TEXT NOT NULL,
        speaker TEXT NOT NULL,
        mark TEXT NOT NULL,
        roll INTEGER NOT NULL,
        chars INTEGER NOT NULL,
        dialog TEXT,
        at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS list_told_to ON list_told (session);
    CREATE TABLE IF NOT EXISTS list_noting (list TEXT PRIMARY KEY, at INTEGER NOT NULL);";

/// How long after a machine last listed a session it may still send its last words.
const LAST_WORDS: u64 = 7 * DAY;
/// How long what was passed on can wait in a session's queue, and how late a row can come and still be
/// told from it: the notes are kept for both together. An older row may be anybody's.
const QUEUE: u64 = DAY;
const LATE: u64 = 7 * DAY;
/// How often it is written down that a session is still there.
const STILL: u64 = 60 * 1000;
/// Around when they were passed on, words are looked for among the lines of a message: what waits for a
/// session is put together. Later only as a message of their own, as they can have waited in a queue;
/// earlier not at all.
const BEFORE: u64 = 2 * 60 * 1000;
const NEAR: u64 = 60 * 60 * 1000;
/// How far a machine's clock may be off before its times are put right.
const OFF: u64 = 5 * 1000;
/// The longest id of a row.
const MAX_KEY: usize = 128;

/// Whose words went to a session through this server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    /// The owner's, from a view.
    Owner,
    /// The owner's, passed on by a plugin.
    Plugin,
    /// Another session's, or a command's.
    Program,
}

impl Speaker {
    fn name(self) -> &'static str {
        match self {
            Speaker::Owner => "owner",
            Speaker::Plugin => "plugin",
            Speaker::Program => "program",
        }
    }

    /// Where the words come from; `None`: they are not the owner's.
    fn source(name: &str) -> Option<Source> {
        match name {
            "owner" => Some(Source::Typed),
            "plugin" => Some(Source::Relayed),
            _ => None,
        }
    }
}

/// Words on their way to a session.
#[derive(Clone, Copy, Debug)]
pub struct Deed<'a> {
    /// Empty for a session that they start.
    pub session: &'a str,
    pub speaker: Speaker,
    pub text: &'a str,
    /// The dialog that they answer.
    pub dialog: Option<&'a str>,
}

/// The note of one [`Deed`], to take back when nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Told(i64);

/// An answer in a session's question dialog that a view sent and the session has.
#[derive(Clone, Debug)]
pub struct Pressed {
    pub session: String,
    pub dialog: String,
    pub text: String,
    pub asked: String,
    pub picked: bool,
}

/// A note of [`ListStore::told`] as it is looked for.
struct Noted {
    id: i64,
    speaker: String,
    print: Print,
    dialog: Option<String>,
    at: u64,
}

fn mark(letters: &str) -> String {
    hex::encode(&Sha256::digest(letters.as_bytes())[..16])
}

/// The fingerprint of a text's words.
#[derive(Clone, Debug, Default, PartialEq)]
struct Print {
    mark: String,
    /// A quicker one of its letters alone, to look for it in a longer text.
    roll: u64,
    /// How many letters; 0: only signs.
    chars: usize,
}

impl Print {
    fn of(text: &str) -> Print {
        let all = letters(text);
        let bare = || all.chars().filter(|c| c.is_alphanumeric());
        Print {
            mark: mark(&all),
            roll: bare().fold(0, roll),
            chars: bare().count(),
        }
    }
}

/// A polynomial hash modulo a prime, one letter further.
const PRIME: u64 = (1 << 61) - 1;
const BASE: u64 = 0x1b87_3593_cc9e_2d51 % PRIME;

fn times(a: u64, b: u64) -> u64 {
    (u128::from(a) * u128::from(b) % u128::from(PRIME)) as u64
}

fn roll(hash: u64, c: char) -> u64 {
    (times(hash, BASE) + u64::from(u32::from(c))) % PRIME
}

/// Credentials masked until masking changes nothing: a row was masked before it came here, and once
/// more is not always the same.
fn masked(text: &str) -> String {
    let mut text = redact(text);
    for _ in 0..8 {
        let again = redact(&text);
        if again == text {
            break;
        }
        text = again;
    }
    text
}

/// Takes the lines out of `text` that `noted` is the fingerprint of; whether they were there. Takes
/// time in proportion to `text`, whatever is in it.
fn cut_out(text: &mut String, noted: &Print) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    // All letters in a row, and at the start of each line: how much of them, how many, their hash.
    let mut all = String::with_capacity(text.len());
    let mut starts = Vec::with_capacity(lines.len() + 1);
    let (mut counted, mut hash) = (0, 0);
    for l in &lines {
        starts.push((all.len(), counted, hash));
        for c in letters(l).chars().filter(|c| c.is_alphanumeric()) {
            all.push(c);
            counted += 1;
            hash = roll(hash, c);
        }
    }
    starts.push((all.len(), counted, hash));
    let mute = |i: usize| starts[i].1 == starts[i + 1].1;
    let found = match noted.chars {
        0 => signs(&lines, mute, noted),
        n => {
            let ahead = (0..n.min(counted)).fold(1, |p, _| times(p, BASE));
            let is = |from: usize, to: usize| {
                let ((a, _, before), (b, _, after)) = (starts[from], starts[to]);
                (after + PRIME - times(before, ahead)) % PRIME == noted.roll
                    && mark(&all[a..b]) == noted.mark
            };
            let mut to = 0;
            (0..lines.len()).filter(|i| !mute(*i)).find_map(|from| {
                while to < lines.len() && starts[to].1 - starts[from].1.min(starts[to].1) < n {
                    to += 1;
                }
                (starts[to].1 - starts[from].1 == n && is(from, to)).then_some((from, to))
            })
        }
    };
    let Some((mut from, mut to)) = found else {
        return false;
    };
    // The lines beside them that have only signs could be theirs too.
    if noted.chars > 0 {
        while from > 0 && mute(from - 1) {
            from -= 1;
        }
        while to < lines.len() && mute(to) {
            to += 1;
        }
    }
    *text = [&lines[..from], &lines[to..]].concat().join("\n");
    true
}

/// The lines without letters that `noted` is: one of them, or all that stand together.
fn signs(lines: &[&str], mute: impl Fn(usize) -> bool, noted: &Print) -> Option<(usize, usize)> {
    let is = |of: &[&str]| mark(&letters(&of.join("\n"))) == noted.mark;
    let mut i = 0;
    while i < lines.len() {
        let from = i;
        while i < lines.len() && mute(i) {
            i += 1;
        }
        let one = (from..i).find(|l| !lines[*l].trim().is_empty() && is(&lines[*l..=*l]));
        if let Some(l) = one {
            return Some((l, l + 1));
        }
        if i > from + 1 && is(&lines[from..i]) {
            return Some((from, i));
        }
        i = i.max(from + 1);
    }
    None
}

fn dialog_key(id: &str) -> String {
    format!("dialog:{id}")
}

impl ListStore {
    /// Which of the `sessions` that `machine` reports have a list, whose words it is to send. One
    /// belongs to the list whose assistant it is, else to that of its project, in its own profile.
    pub fn wanted(
        &self,
        machine: &str,
        sessions: &[SessionInfo],
        now: u64,
    ) -> Result<Vec<Wanted>, ListError> {
        let lists = self.all()?;
        if lists.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Vec::new();
        for s in sessions {
            let its = |h: &Head| Some(h.profile.as_str()) == s.profile.as_deref();
            let mine = || lists.iter().filter(|(h, _)| its(h));
            let assistant = mine().find(|(_, a)| a.assistant.as_deref().is_some_and(|i| s.is(i)));
            let project = || mine().find(|(h, _)| !h.project.is_empty() && h.project == s.project);
            let Some((head, _)) = assistant.or_else(project) else {
                continue;
            };
            // A list from before this server took notes: whose the words until now are nobody knows.
            let sql = "INSERT OR IGNORE INTO list_noting (list, at) VALUES (?1, ?2)";
            tx.execute(sql, params![head.id, now as i64])?;
            let (id, called) = (s.session_id.as_str(), redact(&s.name));
            let was: Option<(String, String, i64)> = tx
                .query_row(
                    "SELECT list, name, at FROM list_sessions WHERE session = ?1 AND machine = ?2",
                    [id, machine],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if was.as_ref().is_none_or(|(list, ..)| *list != head.id) {
                // No list wanted those rows, so they are never sent.
                let before = head.made_at.saturating_sub(BEFORE) as i64;
                let sql = "DELETE FROM list_told WHERE session = ?1 AND at < ?2";
                tx.execute(sql, params![id, before])?;
            }
            let same = was.is_some_and(|(list, name, at)| {
                list == head.id && name == called && now.saturating_sub(at as u64) < STILL
            });
            if !same {
                tx.execute(
                    "INSERT OR REPLACE INTO list_sessions (session, machine, list, name, at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![id, machine, head.id, called, now as i64],
                )?;
            }
            out.push(Wanted {
                session: id.to_owned(),
                list: head.id.clone(),
                since: head.made_at,
            });
        }
        tx.commit()?;
        Ok(out)
    }

    /// The machines that lately had sessions of list `id`, and when each last said so.
    pub fn machines(&self, id: &str, now: u64) -> Result<BTreeMap<String, u64>, ListError> {
        let conn = self.conn();
        let mut q = conn.prepare(
            "SELECT machine, MAX(at) FROM list_sessions WHERE list = ?1 AND at > ?2 GROUP BY machine",
        )?;
        let since = now.saturating_sub(LAST_WORDS) as i64;
        let rows = q.query_map(params![id, since], |r| {
            Ok((r.get(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Note words that go to a session now, before they do. `None` where no list could want them.
    pub fn told(&self, deed: Deed<'_>, now: u64) -> Result<Option<Told>, ListError> {
        let conn = self.conn();
        let any: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM lists)", [], |r| r.get(0))?;
        // What the owner sends to a session that runs needs no note: it is typed.
        if !any || deed.speaker == Speaker::Owner && !deed.session.is_empty() {
            return Ok(None);
        }
        drop(conn);
        let print = Print::of(&cut(&masked(deed.text), MAX_RAW));
        let conn = self.conn();
        conn.execute(
            "INSERT INTO list_told (session, speaker, mark, roll, chars, dialog, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                deed.session,
                deed.speaker.name(),
                print.mark,
                print.roll as i64,
                print.chars as i64,
                deed.dialog.filter(|d| !d.is_empty()),
                now as i64
            ],
        )?;
        Ok(Some(Told(conn.last_insert_rowid())))
    }

    /// Nothing of it was sent.
    pub fn untold(&self, told: Told) -> Result<(), ListError> {
        (self.conn()).execute("DELETE FROM list_told WHERE id = ?1", [told.0])?;
        Ok(())
    }

    /// The session `session` was started with those words.
    pub fn started(&self, told: Told, session: &str) -> Result<(), ListError> {
        let sql = "UPDATE list_told SET session = ?2 WHERE id = ?1";
        self.conn().execute(sql, params![told.0, session])?;
        Ok(())
    }

    /// Note what `machine` read in its session `session`, sent when its clock said `clock`; how many of
    /// them are new messages. One it doesn't list, or that no list wants, is [`ListError::Unknown`].
    pub fn heard(
        &self,
        machine: &str,
        session: &str,
        automated: bool,
        (mut typed, clock): (Vec<Typed>, u64),
        now: u64,
    ) -> Result<usize, ListError> {
        // Before anybody has to wait for it.
        for t in &mut typed {
            t.text = cut(&masked(&t.text), MAX_RAW);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let since = now.saturating_sub(LAST_WORDS) as i64;
        let (list, name): (String, String) = tx
            .query_row(
                "SELECT list, name FROM list_sessions
                 WHERE session = ?1 AND machine = ?2 AND at > ?3",
                params![session, machine, since],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(ListError::Unknown)?;
        if clock > 0 && clock.abs_diff(now) > OFF {
            for t in &mut typed {
                t.at = (t.at.saturating_add(now)).saturating_sub(clock);
            }
        }
        typed.sort_by_key(|t| t.at);
        let noting: Option<i64> = tx
            .query_row("SELECT at FROM list_noting WHERE list = ?1", [&list], |r| {
                r.get(0)
            })
            .optional()?;
        let known_since = (noting.map_or(now, |at| at as u64)).max(now.saturating_sub(LATE));
        let who = format!("machine {machine}");
        let add = |head: &mut Head, l: &mut crate::fleet::list::Whole| {
            let mut new = 0;
            for t in typed {
                if t.id.is_empty() || t.id.len() > MAX_KEY || t.at < head.made_at {
                    continue;
                }
                let keys: Vec<String> = match t.dialog {
                    true => [Some(&t.id), t.stood_in.as_ref()]
                        .into_iter()
                        .flatten()
                        .map(|id| dialog_key(id))
                        .collect(),
                    false => vec![t.id.clone()],
                };
                let mut known = None;
                for k in &keys {
                    known = known.or(heard(&tx, &head.id, k)?);
                }
                if let Some(n) = known {
                    // By its other id too, from now on.
                    for k in &keys {
                        hear(&tx, &head.id, k, n)?;
                    }
                    // What was passed on to a dialog that a view had answered came to nothing.
                    for id in [Some(&t.id), t.stood_in.as_ref()].into_iter().flatten() {
                        let sql = "DELETE FROM list_told WHERE session = ?1 AND dialog = ?2";
                        tx.execute(sql, [session, id])?;
                    }
                    continue;
                }
                let n = whose(&tx, session, &t, (automated, known_since))?.map(
                    |(text, asked, source)| {
                        new += 1;
                        let said = Message {
                            text,
                            at: t.at.min(now),
                            source,
                            key: Some(keys[0].clone()),
                            session: Some(session.to_owned()),
                            session_name: Some(name.clone()),
                            to: None,
                            change: None,
                            about: None,
                            seen_at: None,
                            asked: asked.as_deref().map(redact),
                            picked: t.picked,
                            pictures: t.pictures,
                            sorted_at: None,
                            read_at: None,
                            left_out: Vec::new(),
                            more: Map::new(),
                        };
                        l.hear(said).0
                    },
                );
                for k in &keys {
                    hear(&tx, &head.id, k, n)?;
                }
            }
            Ok(new)
        };
        let (new, _) = self.change_in(&tx, &list, (&who, "typed"), now, add)?;
        tx.commit()?;
        Ok(new)
    }

    /// Note an answer that view `view` sent into a session's dialog, once the session has it: once for
    /// each dialog, whoever says so first. Nothing where the session has no list.
    pub fn pressed(&self, view: &str, p: Pressed, now: u64) -> Result<(), ListError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let its: Option<(String, String)> = tx
            .query_row(
                "SELECT list, name FROM list_sessions WHERE session = ?1 AND at > ?2
                 ORDER BY at DESC LIMIT 1",
                params![p.session, now.saturating_sub(LAST_WORDS) as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((list, name)) = its else {
            return Ok(());
        };
        let key = dialog_key(&p.dialog);
        let add = |head: &mut Head, l: &mut crate::fleet::list::Whole| {
            if let Some(n) = heard(&tx, &head.id, &key)?.flatten() {
                // Its machine was faster, and couldn't know that it was a press. What was pressed is
                // what this server saw, not what a machine says it was.
                if let Some(m) = l.messages.get_mut(&n) {
                    if m.source != Source::Pressed {
                        m.source = Source::Pressed;
                        let text = redact(&p.text);
                        if m.text != text {
                            // Whoever sorted it read something else.
                            m.sorted_at = None;
                            m.seen_at = None;
                        }
                        m.text = text;
                        m.asked = Some(redact(&p.asked));
                        (m.picked, m.pictures) = (p.picked, 0);
                    }
                }
                return Ok(());
            }
            let said = Message {
                text: redact(&p.text),
                at: now,
                source: Source::Pressed,
                key: Some(key.clone()),
                session: Some(p.session),
                session_name: Some(name),
                to: None,
                change: None,
                about: None,
                seen_at: None,
                asked: Some(redact(&p.asked)),
                picked: p.picked,
                pictures: 0,
                sorted_at: None,
                read_at: None,
                left_out: Vec::new(),
                more: Map::new(),
            };
            let n = l.hear(said).0;
            // Also where another session's same answer was there first.
            let sql = "INSERT OR REPLACE INTO list_heard (list, key, n) VALUES (?1, ?2, ?3)";
            tx.execute(sql, params![head.id, key, n as i64])?;
            Ok(())
        };
        let who = format!("view {view}");
        match self.change_in(&tx, &list, (&who, "answered"), now, add) {
            Ok(_) => Ok(tx.commit()?),
            // Deleted, or shut since.
            Err(ListError::Unknown | ListError::Refused(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// What the owner said with a message, what it was asked, and where it comes from.
type Theirs = (String, Option<String>, Source);

/// The words of `t` that are the owner's. What was passed on to the session is looked for in the row as
/// it is, before anything is taken for a quote, a command or pooltime's, and is used up by it. What was
/// typed before `known_since` has no such note any more. Its text is [`masked`].
fn whose(
    tx: &Transaction<'_>,
    session: &str,
    t: &Typed,
    (automated, known_since): (bool, u64),
) -> Result<Option<Theirs>, ListError> {
    let mut text = t.text.clone();
    let its = |text: &str, source| match t.dialog {
        true => {
            let text = cut(text.trim(), MAX_TEXT - 4);
            Some((text, t.asked.clone(), source)).filter(|(t, ..)| !t.is_empty())
        }
        false => shape(text, t.pictures).map(|s| (s.text, s.asked, source)),
    };
    let sql = "SELECT id, speaker, mark, roll, chars, dialog, at FROM list_told
               WHERE session = ?1 OR (session = '' AND ?2) ORDER BY session = '', id";
    let mut q = tx.prepare_cached(sql)?;
    let noted = q.query_map(params![session, t.start.is_some()], |r| {
        Ok(Noted {
            id: r.get(0)?,
            speaker: r.get(1)?,
            print: Print {
                mark: r.get(2)?,
                roll: r.get::<_, i64>(3)? as u64,
                chars: r.get::<_, i64>(4)? as usize,
            },
            dialog: r.get(5)?,
            at: r.get::<_, i64>(6)? as u64,
        })
    })?;
    // What the row says as a whole: as it is, and as the command that it was written for.
    let marks = |text: &str| {
        let all = [Some(text.to_owned()), as_command(text)];
        all.map(|t| t.map(|t| mark(&letters(&t))).unwrap_or_default())
    };
    let mut is = marks(&text);
    let (mut cut, mut relayed) = (false, false);
    for n in noted.collect::<Result<Vec<_>, _>>()? {
        let ids = [Some(&t.id), t.stood_in.as_ref()];
        let of_dialog = t.dialog && n.dialog.is_some() && ids.contains(&n.dialog.as_ref());
        let start = t.start.is_some();
        let waits = n.at.saturating_sub(BEFORE)..=n.at.saturating_add(QUEUE);
        if !of_dialog && !start && !waits.contains(&t.at) {
            continue;
        }
        let whole = of_dialog || is.contains(&n.print.mark);
        let before = text.clone();
        let near = start || t.at < n.at.saturating_add(NEAR);
        if !whole && !(near && !t.dialog && cut_out(&mut text, &n.print)) {
            continue;
        }
        tx.execute("DELETE FROM list_told WHERE id = ?1", [n.id])?;
        match Speaker::source(&n.speaker) {
            Some(source) if whole => return Ok(its(&before, source)),
            None if whole => return Ok(None),
            // A part of a longer one: it stays, as no more than what a plugin says.
            Some(source) => {
                relayed |= source == Source::Relayed;
                text = before;
            }
            None => {
                cut = true;
                is = marks(&text);
            }
        }
        if text.trim().is_empty() {
            return Ok(None);
        }
    }
    let source = match t.start {
        // Its own start, whatever else was sent to it.
        Some(Start::Session) => return Ok(None),
        _ if relayed => Source::Relayed,
        _ if t.at < known_since => Source::Start,
        None => Source::Typed,
        Some(_) if cut => Source::Typed,
        Some(Start::Nobody) if !automated => Source::Typed,
        Some(_) => Source::Start,
    };
    Ok(its(&text, source))
}

/// The number of the message that `key` is on list `list` (none: nothing of the owner's), where it was
/// heard before.
fn heard(tx: &Transaction<'_>, list: &str, key: &str) -> Result<Option<Option<u64>>, ListError> {
    let sql = "SELECT n FROM list_heard WHERE list = ?1 AND key = ?2";
    let n: Option<Option<i64>> = tx.query_row(sql, [list, key], |r| r.get(0)).optional()?;
    Ok(n.map(|n| n.map(|n| n as u64)))
}

fn hear(tx: &Transaction<'_>, list: &str, key: &str, n: Option<u64>) -> Result<(), ListError> {
    tx.execute(
        "INSERT OR IGNORE INTO list_heard (list, key, n) VALUES (?1, ?2, ?3)",
        params![list, key, n.map(|n| n as i64)],
    )?;
    Ok(())
}

/// Forget what never came, and sessions long gone.
pub(super) fn sweep(tx: &Transaction<'_>, now: u64) -> Result<(), ListError> {
    let before = |keep: u64| now.saturating_sub(keep) as i64;
    tx.execute(
        "DELETE FROM list_told WHERE at < ?1",
        [before(LATE + QUEUE)],
    )?;
    let sql = "DELETE FROM list_sessions WHERE at < ?1";
    tx.execute(sql, [before(LAST_WORDS)])?;
    Ok(())
}

#[cfg(test)]
mod tests;
