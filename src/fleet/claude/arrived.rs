//! Whether words sent to a session got there, by what Claude Code wrote since: for a reply whose
//! delivery nobody heard the end of, before it is sent again.
//!
//! A message sent to a session is an `enqueue` row at once, whether or not a turn runs, and later
//! the user's message or a `queued_command`. One that answered a dialog is in that call's result
//! alone, and one for a session that did not run waits in its job's `state.json`.
//!
//! The same words may have been sent more than once, on purpose. So each row is given to the reply
//! known to have been delivered then ([`Other`]), and only one that is left over is the reply
//! looked for.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{bail, Result};
use serde_json::Value;

use super::reply::REPLY_UNSURE;
use super::state::parse_iso_ms;
use super::ClaudeCli;

/// Read first of a transcript's end; more when that doesn't reach back far enough.
const FIRST_READ: u64 = 2_000_000;
/// How long after its row was written a reply may be noted as delivered.
const NOTED: u64 = 2_000;
/// Other replies older than this have long been taken by a turn.
const OTHERS_FOR: u64 = 24 * 60 * 60 * 1000;
/// Claude Code's plan prompt.
pub(crate) const PLAN: &str = "ExitPlanMode";
/// How the result of an approved plan begins, and what comes before the owner's own words in that
/// of a refused call (Claude Code 2.1.358).
pub(crate) const APPROVED: &str = "User has approved";
const REFUSED: &str = "the user said:";

/// Another reply the session has.
#[derive(Clone, Debug, Default)]
pub struct Other {
    /// When it was first tried, and when it was known to be there (Unix ms).
    pub at: u64,
    pub sent: u64,
    /// Whether it says the same, and the same but for what isn't a letter or digit.
    pub same_words: bool,
    pub same_letters: bool,
    /// The dialog whose hook took it.
    pub dialog: Option<String>,
    /// The dialog it was for, which may have it, or else the session as a message.
    pub named: Option<String>,
}

/// The reply that is looked for.
pub struct Sought<'a> {
    pub text: &'a str,
    /// The dialog it names, or whose hook it went to.
    pub dialog: Option<&'a str>,
    /// Whether it names that one itself: then it was sent once the dialog was there.
    pub names: bool,
    /// Whether the session may have been given it: a try whose end nobody knows, or one that was
    /// made on another machine.
    pub given: bool,
    /// Whether that is so lately that word of it may still come.
    pub doubt: bool,
    /// Since when (Unix ms).
    pub since: u64,
    pub others: Vec<Other>,
}

impl ClaudeCli {
    /// When the reply got to the session; now when it is queued for it. Fails where that can't be
    /// told ([`REPLY_UNSURE`]).
    pub async fn arrived(&self, session_id: &str, sought: Sought<'_>) -> Result<Option<u64>> {
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let (text, dialog) = (sought.text.to_owned(), sought.dialog.map(str::to_owned));
        let (since, others) = (sought.since, sought.others);
        let (given, doubt, names) = (sought.given, sought.doubt, sought.names);
        tokio::task::spawn_blocking(move || {
            let sought = Sought {
                text: &text,
                dialog: dialog.as_deref(),
                names,
                given,
                doubt,
                since,
                others,
            };
            let job = super::peek::job_for_session(&dir, &sid);
            let state = job.and_then(|j| super::peek::read_state(&dir, &j));
            let queued = state.as_ref().and_then(|s| s.get("queuedPrompt")?.as_str());
            let path = super::peek::transcript_path(&dir, &sid, state.as_ref());
            // Its call may be written by now, with an id of its own.
            let stands_in = sought.dialog.is_some_and(super::unwritten::is_stand_in);
            let dialogs = path.as_deref().filter(|_| stands_in);
            let dialogs = dialogs.and_then(super::peek::dialogs).unwrap_or_default();
            let sought = Sought {
                dialog: sought.dialog.map(|id| dialogs.real(id)),
                ..sought
            };
            let rows = match path {
                Some(path) => end_from(&path, sought.from())?,
                // A session that never ran has none.
                None => String::new(),
            };
            sought.find(&rows, queued)
        })
        .await?
    }
}

impl ClaudeCli {
    /// When the session wrote last, going by its transcript.
    pub async fn wrote_last(&self, session_id: &str) -> Option<u64> {
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let last = tokio::task::spawn_blocking(move || {
            let job = super::peek::job_for_session(&dir, &sid);
            let state = job.and_then(|j| super::peek::read_state(&dir, &j));
            let path = super::peek::transcript_path(&dir, &sid, state.as_ref())?;
            end_from(&path, u64::MAX)
                .ok()?
                .lines()
                .filter_map(written)
                .max()
        });
        last.await.ok()?
    }
}

/// What Claude Code tells a session that it started again after a crash.
pub(crate) const RESTARTED: &str =
    "this session was automatically restarted after its process exited";

/// What a person has said in a conversation since some time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Since {
    /// The words sought, whatever else.
    Its,
    Other,
    Nothing,
}

/// Whether a turn has read `text` since then (Unix ms), or else something else of a person's, by the
/// transcript at `path`. What only waited for a turn in a process that is gone went with that.
pub(super) fn said_since(path: &Path, text: &str, since: u64) -> Result<Since> {
    let sought = Sought {
        text,
        dialog: None,
        names: false,
        given: false,
        doubt: false,
        since,
        others: Vec::new(),
    };
    let rows = end_from(path, since)?;
    let found = sought.rows(&rows)?;
    if !found.taken.is_empty() || !found.dialogs.is_empty() {
        return Ok(Since::Its);
    }
    let other = |line: &str| {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            return false;
        };
        let at = row["timestamp"].as_str().and_then(parse_iso_ms);
        let own = row["isMeta"] == true || row["isSidechain"] == true;
        if own || at.is_none_or(|at| at < since) {
            return false;
        }
        // Typed while a turn ran, which took it along.
        let att = &row["attachment"];
        if att["type"] == "queued_command" {
            return theirs(&att["origin"]) && !said(&att["prompt"]).contains("<task-notification>");
        }
        if row["type"] != "user" {
            return false;
        }
        let content = &row["message"]["content"];
        let mut parts = content.as_array().into_iter().flatten();
        match parts.find(|c| c["type"] == "tool_result") {
            // Their answer to a question or a plan.
            Some(result) => {
                let text = said(&result["content"]);
                row["toolUseResult"]["answers"].is_object()
                    || text.trim_start().starts_with(APPROVED)
                    || text.contains(REFUSED)
            }
            None => theirs(&row["origin"]) && !said(content).contains(RESTARTED),
        }
    };
    Ok(match rows.lines().any(other) {
        true => Since::Other,
        false => Since::Nothing,
    })
}

/// The end of the transcript at `path`, from before `since` on (or all of it).
fn end_from(path: &Path, since: u64) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.seek(SeekFrom::End(0))?;
    let mut want = FIRST_READ;
    loop {
        f.seek(SeekFrom::Start(len.saturating_sub(want)))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf).into_owned();
        let first = text.lines().find_map(written);
        if want >= len || first.is_some_and(|at| at < since) {
            return Ok(text);
        }
        want *= 4;
    }
}

fn written(line: &str) -> Option<u64> {
    let row: Value = serde_json::from_str(line).ok()?;
    parse_iso_ms(row.get("timestamp")?.as_str()?)
}

/// When rows with the words sought were written.
#[derive(Default)]
struct Rows {
    /// Put in the session's queue.
    queued: Vec<u64>,
    /// Taken by a turn: those from the queue again, and some that were never in it.
    taken: Vec<u64>,
    /// In the result of a dialog, with its id.
    dialogs: Vec<(u64, String)>,
    /// They may have approved a plan, whose result does not say so.
    approved: bool,
    /// When the dialog that the reply names was opened.
    asked: u64,
}

impl Sought<'_> {
    /// From when on the transcript is read: the rows of the others with the same words tell which
    /// are not this one's.
    fn from(&self) -> u64 {
        let same = |o: &&Other| o.same_words || o.same_letters;
        let recent = |o: &&Other| o.sent + OTHERS_FOR > self.since;
        let others = self.others.iter().filter(same).filter(recent);
        others.map(|o| o.at).fold(self.since, u64::min)
    }

    fn find(&self, rows: &str, queued: Option<&str>) -> Result<Option<u64>> {
        let mut found = self.rows(rows)?;
        let from = self.from();
        let mut others: Vec<&Other> = (self.others.iter())
            .filter(|o| o.at >= from && o.dialog.is_none())
            .collect();
        let during = |o: &Other, at: u64| (o.at..=o.sent + NOTED).contains(&at);

        for (at, id) in &found.dialogs {
            if self.dialog == Some(id) && *at >= self.since {
                return Ok(Some(*at));
            }
            if (self.others.iter()).any(|o| o.dialog.as_ref() == Some(id)) {
                continue;
            }
            // One that Claude Code's background service gave the dialog.
            let its = |o: &&Other| {
                o.same_letters
                    && match &o.named {
                        Some(named) => named == id,
                        None => during(o, *at),
                    }
            };
            match others.iter().position(its) {
                Some(i) => drop(others.remove(i)),
                None if self.dialog.is_none() && *at >= self.since => return Ok(Some(*at)),
                None => {}
            }
        }
        others.retain(|o| o.same_words);

        // Each row that was queued is taken by a turn later: the same message.
        let take_after = |taken: &mut Vec<u64>, at: u64| {
            let i = taken.iter().position(|t| *t >= at);
            i.map(|i| taken.remove(i)).is_some()
        };
        for at in &found.queued {
            take_after(&mut found.taken, *at);
        }
        others.retain(|o| {
            let its = found.queued.iter().enumerate();
            let its = its.filter(|(_, at)| during(o, **at));
            match its.min_by_key(|(_, at)| o.sent.abs_diff(**at)) {
                Some((i, _)) => {
                    found.queued.remove(i);
                    false
                }
                None => true,
            }
        });
        others.retain(|o| !take_after(&mut found.taken, o.at));
        let left = found.queued.iter().chain(&found.taken);
        let since = self.since.max(found.asked);
        if let Some(at) = left.filter(|at| **at >= since).min() {
            return Ok(Some(*at));
        }
        // What waits for a session that does not run may be one of the others too.
        let waits = queued.is_some_and(|q| Words::of(self.text).within(q));
        if waits && others.is_empty() {
            return Ok(Some(crate::util::now_ms()));
        }
        if found.approved {
            bail!("a plan was approved, perhaps by this reply; {REPLY_UNSURE}");
        }
        Ok(None)
    }

    fn rows(&self, rows: &str) -> Result<Rows> {
        let want = Words::of(self.text);
        let from = self.from();
        let mut out = Rows::default();
        // The dialogs so far, and whether each is a plan.
        let mut asked: HashMap<String, bool> = HashMap::new();
        for line in rows.lines() {
            let may_be = [
                "\"enqueue\"",
                "\"queued_command\"",
                "\"user\"",
                crate::fleet::dialog::TOOL,
                PLAN,
            ];
            if !may_be.iter().any(|w| line.contains(w)) {
                continue;
            }
            let Ok(row) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let of = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or_default();
            let content = row.pointer("/message/content");
            let parts = || content.and_then(Value::as_array).into_iter().flatten();
            if of("type") == "assistant" {
                for c in parts().filter(|c| c["type"] == "tool_use") {
                    let is = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
                    let plan = is("name") == PLAN;
                    if plan || is("name") == crate::fleet::dialog::TOOL {
                        asked.insert(is("id").to_owned(), plan);
                        if self.names && self.dialog == Some(is("id")) {
                            out.asked = parse_iso_ms(of("timestamp")).unwrap_or_default();
                        }
                    }
                }
                continue;
            }
            let Some(at) = parse_iso_ms(of("timestamp")).filter(|at| *at >= from) else {
                continue;
            };
            let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
            match of("type") {
                "queue-operation" if of("operation") == "enqueue" && want.are(of("content")) => {
                    out.queued.push(at);
                }
                "attachment" => {
                    let att = &row["attachment"];
                    if att["type"] == "queued_command"
                        && theirs(&att["origin"])
                        && want.are(&said(&att["prompt"]))
                    {
                        out.taken.push(at);
                    }
                }
                "user" if !flag("isMeta") && !flag("isSidechain") => {
                    if let Some(r) = parts().find(|c| c["type"] == "tool_result") {
                        let id = r["tool_use_id"].as_str().unwrap_or_default();
                        let Some(plan) = asked.get(id) else {
                            continue;
                        };
                        match self.answered(&want, &row, r, (id, *plan)) {
                            Its::Yes => out.dialogs.push((at, id.to_owned())),
                            Its::Perhaps => out.approved |= at >= self.since,
                            Its::No => {}
                        }
                    } else if theirs(&row["origin"]) {
                        // Those queued for a session that did not run are one message.
                        let said = content.map(said).unwrap_or_default();
                        if want.within(&said) || want.ran(&said) {
                            out.taken.push(at);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(out)
    }
}

/// Whether a dialog's result is the reply's.
enum Its {
    Yes,
    No,
    Perhaps,
}

impl Sought<'_> {
    /// Whether the dialog `id`, a `plan` or a question, was answered with the words `want`. For a
    /// reply that does not name it they have to be all that its result says.
    fn answered(&self, want: &Words, row: &Value, result: &Value, (id, plan): (&str, bool)) -> Its {
        let is = |yes: bool| if yes { Its::Yes } else { Its::No };
        let named = self.dialog == Some(id);
        let text = said(&result["content"]);
        if let Some((_, theirs)) = text.split_once(REFUSED) {
            return is(if named {
                want.within(theirs)
            } else {
                want.are(theirs)
            });
        }
        if plan {
            // An approval has none of the words that gave it.
            if !text.trim_start().starts_with(APPROVED) || !self.given {
                return Its::No;
            }
            let its = |o: &Other| o.named.as_deref() == Some(id);
            return match self.dialog {
                Some(_) if !named => Its::No,
                Some(_) if want.approve() => Its::Yes,
                Some(_) if self.doubt && !want.decline() => Its::Perhaps,
                // To send it now could approve something else. Not where it was another reply.
                None if want.approve() && self.doubt && !self.others.iter().any(its) => {
                    Its::Perhaps
                }
                _ => Its::No,
            };
        }
        let given = row.pointer("/toolUseResult/answers");
        let given = given.and_then(Value::as_object).into_iter().flatten();
        let given: Vec<&str> = given.filter_map(|(_, v)| v.as_str()).collect();
        if named {
            let mine = letters(self.text);
            return is(!mine.is_empty() && given.iter().any(|v| letters(v) == mine));
        }
        // Several picks are written in quotes.
        let bare = |t: &str| even(&t.replace('"', ""));
        let mine = bare(self.text);
        is(!mine.is_empty() && matches!(given[..], [v] if bare(v) == mine))
    }
}

/// `text` as two replies are compared: the same however it is spaced and wherever its images are
/// kept.
pub(crate) fn even(text: &str) -> String {
    Words::of(text).lines.join("\n")
}

/// [`even`], its letters and digits alone: an answer to a question that takes several is written
/// with its parts in quotes.
pub(crate) fn letters(text: &str) -> String {
    let all = even(text);
    let bare: String = all.chars().filter(|c| c.is_alphanumeric()).collect();
    match bare.is_empty() {
        true => all,
        false => bare,
    }
}

/// Whether `text` says yes to a plan and nothing else, by its words alone.
pub(crate) fn says_yes(text: &str) -> bool {
    Words::of(text).approve()
}

/// Whether a message is a person's: Claude Code says so, or says nothing.
fn theirs(origin: &Value) -> bool {
    let kind = origin.get("kind").and_then(Value::as_str);
    kind.is_none_or(|k| k == "human")
}

/// The text of a message's content, or of its blocks.
pub(super) fn said(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().filter_map(|p| p.get("text")?.as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// A message as it is compared: its lines with their spacing evened out, without the tags of its
/// images (each delivery saves them under other names).
struct Words {
    lines: Vec<String>,
}

impl Words {
    fn of(text: &str) -> Words {
        let mut bare = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("[Image") {
            let tag = &rest[start..];
            bare.push_str(&rest[..start]);
            let is = tag.starts_with("[Image #") || tag.starts_with("[Image: source: ");
            match tag.find(']').filter(|_| is) {
                Some(end) => rest = &tag[end + 1..],
                None => {
                    bare.push_str("[Image");
                    rest = &tag["[Image".len()..];
                }
            }
        }
        bare.push_str(rest);
        let even = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
        let lines = bare.lines().map(even).filter(|l| !l.is_empty());
        Words {
            lines: lines.collect(),
        }
    }

    fn are(&self, text: &str) -> bool {
        self.lines == Words::of(text).lines && (!self.lines.is_empty() || text.contains("[Image"))
    }

    /// Whether they are `text`, or whole lines of it, one after the other.
    fn within(&self, text: &str) -> bool {
        let n = self.lines.len();
        self.are(text) || (n > 0 && Words::of(text).lines.windows(n).any(|w| w == self.lines))
    }

    /// Whether `text` is the row of the slash command they are.
    fn ran(&self, text: &str) -> bool {
        let tag = |name: &str| {
            let (_, rest) = text.split_once(&format!("<{name}>"))?;
            Some(rest.split_once(&format!("</{name}>"))?.0.trim())
        };
        let Some(name) = tag("command-name") else {
            return false;
        };
        let args = tag("command-args").unwrap_or_default();
        self.are(format!("{name} {args}").trim())
    }

    /// Whether they say yes to a plan and nothing else.
    fn approve(&self) -> bool {
        const YES: &[&str] = &[
            "yes", "y", "yep", "ok", "okay", "approve", "approved", "go", "sure", "lgtm",
        ];
        const BESIDE: &[&str] = &[
            "ahead", "with", "the", "this", "that", "plan", "please", "do", "it", "and", "start",
            "proceed", "continue", "thanks", "looks", "good", "to", "me", "now",
        ];
        let words = self.words();
        words.iter().any(|w| YES.contains(&w.as_str()))
            && (words.iter()).all(|w| YES.contains(&w.as_str()) || BESIDE.contains(&w.as_str()))
    }

    /// Whether they start with a no, which approves nothing.
    fn decline(&self) -> bool {
        const NO: &[&str] = &["no", "n", "nope", "not", "don", "stop", "wait", "keep"];
        (self.words().first()).is_some_and(|w| NO.contains(&w.as_str()))
    }

    fn words(&self) -> Vec<String> {
        let all = self.lines.join(" ").to_lowercase();
        let words = all.split(|c: char| !c.is_alphanumeric());
        words.filter(|w| !w.is_empty()).map(str::to_owned).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const T0: u64 = 1_796_119_260_000;

    fn at(ms: u64) -> String {
        let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(T0 + ms) * 1_000_000);
        let fmt = &time::format_description::well_known::Rfc3339;
        t.unwrap().format(fmt).unwrap()
    }

    fn queued(ms: u64, text: &str) -> Value {
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": at(ms), "content": text})
    }

    fn typed(ms: u64, text: &str) -> Value {
        json!({"type": "user", "timestamp": at(ms), "origin": {"kind": "human"},
               "message": {"role": "user", "content": text}})
    }

    fn seek(rows: &[Value], sought: Sought<'_>) -> Result<Option<u64>> {
        let rows: String = rows.iter().map(|r| format!("{r}\n")).collect();
        let at = sought.find(&rows, None)?;
        Ok(at.map(|at| at - T0))
    }

    fn sought<'a>(text: &'a str, others: &[Other]) -> Sought<'a> {
        Sought {
            text,
            dialog: None,
            names: false,
            given: true,
            doubt: true,
            since: T0,
            others: others.to_vec(),
        }
    }

    fn found(rows: &[Value], text: &str) -> bool {
        seek(rows, sought(text, &[])).unwrap().is_some()
    }

    /// Another reply with the same words, tried and there at these times.
    fn other(at: i64, sent: u64) -> Other {
        Other {
            at: T0.saturating_add_signed(at),
            sent: T0 + sent,
            same_words: true,
            same_letters: true,
            dialog: None,
            named: None,
        }
    }

    #[test]
    fn a_message_is_found_wherever_it_went() {
        let taken = json!({"type": "attachment", "timestamp": at(5), "attachment": {
            "type": "queued_command", "prompt": "Paint it  blue", "origin": {"kind": "human"}}});
        let blocks = json!({"type": "user", "timestamp": at(5),
            "message": {"content": [{"type": "text", "text": "Paint it blue"}]}});
        for row in [
            queued(5, "Paint it blue\n"),
            typed(5, "Paint it blue"),
            taken,
            blocks,
        ] {
            assert!(found(std::slice::from_ref(&row), "Paint it blue"), "{row}");
            assert!(!found(&[row], "Paint it red"));
        }
        // Not before it was sent, nor what others said.
        let peer = json!({"type": "user", "timestamp": at(5), "origin": {"kind": "peer"},
            "message": {"content": "Paint it blue"}});
        let meta = json!({"type": "user", "timestamp": at(5), "isMeta": true,
            "message": {"content": "Paint it blue"}});
        let output = json!({"type": "user", "timestamp": at(5), "message": {"content": [
            {"type": "tool_result", "tool_use_id": "b1", "content": "Paint it blue"}]}});
        let mut before = typed(0, "Paint it blue");
        before["timestamp"] = json!("2026-11-30T00:00:00.000Z");
        for row in [peer, meta, output, before] {
            assert!(!found(std::slice::from_ref(&row), "Paint it blue"), "{row}");
        }
    }

    #[test]
    fn images_commands_and_joined_messages_are_told() {
        let sent = "[Image #1] like this? [Image: source: /t/aa-1.png]";
        let there = "[Image #1] like this? [Image: source: /t/bb-1.png]";
        assert!(found(&[queued(5, there)], sent));
        // An image alone.
        assert!(found(
            &[queued(5, "[Image: source: /t/b.png]")],
            "[Image: source: /t/a.png]"
        ));
        assert!(!found(&[queued(5, "")], "[Image: source: /t/a.png]"));
        let ran =
            "<command-name>/compact</command-name>\n<command-args>keep the plan</command-args>";
        assert!(found(&[typed(5, ran)], "/compact keep the plan"));
        assert!(!found(&[typed(5, ran)], "/compact"));
        // Two that waited for a session that did not run.
        let both = "First this.\nThen\nthat.";
        assert!(found(&[typed(5, both)], "Then\nthat."));
        assert!(!found(&[typed(5, both)], "that"));
    }

    #[test]
    fn an_answered_dialog_has_the_words() {
        let ask = json!({"type": "assistant", "timestamp": at(0), "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {}}]}});
        let end = |answer: &str| {
            json!({"type": "user", "timestamp": at(9), "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "Answered."}]},
                "toolUseResult": {"answers": {"Which fruits?": answer}}})
        };
        assert!(found(&[ask.clone(), end("Plum")], "Plum"));
        assert!(found(
            &[ask.clone(), end("Plum, \"mango, ripe\"")],
            "Plum, mango, ripe"
        ));
        assert!(!found(&[ask.clone(), end("Apple")], "Plum"));
    }

    /// Each row is one reply's, whatever other replies said right then.
    #[test]
    fn each_of_the_same_words_is_found_once() {
        let at = |rows: &[Value], others: &[Other]| seek(rows, sought("yes", others)).unwrap();
        let one = [queued(5_000, "yes"), typed(60_000, "yes")];
        assert_eq!(at(&one, &[]), Some(5_000));
        assert_eq!(at(&one, &[other(4_900, 5_100)]), None, "the other's, twice");
        // Not the row of one that says something else, sent right before.
        let mut else_ = other(4_900, 5_100);
        (else_.same_words, else_.same_letters) = (false, false);
        assert_eq!(at(&one, &[else_]), Some(5_000));
        let both = [
            queued(5_000, "yes"),
            queued(5_200, "yes"),
            typed(9_000, "yes"),
        ];
        assert_eq!(at(&both, &[other(4_900, 5_100)]), Some(5_200));
        assert_eq!(at(&both, &[other(4_900, 5_100), other(5_150, 5_300)]), None);
        // Queued long before this one was sent, and taken by a turn since.
        let long_ago = [queued(0, "yes"), typed(60_000, "yes")];
        let since = |others: Vec<Other>| Sought {
            since: T0 + 30_000,
            ..sought("yes", &others)
        };
        let rows = long_ago.clone();
        assert_eq!(seek(&rows, since(vec![other(0, 100)])).unwrap(), None);
        // One that waited for its session to start was never queued there.
        assert_eq!(at(&[typed(60_000, "yes")], &[other(4_900, 5_100)]), None);
    }

    #[test]
    fn what_waits_for_a_session_to_start_may_be_anothers() {
        let look = |others: &[Other]| sought("yes", others).find("", Some("First.\nyes")).unwrap();
        assert!(look(&[]).is_some());
        assert!(look(&[other(100, 200)]).is_none());
    }

    #[test]
    fn a_dialogs_answer_is_the_reply_it_was_given() {
        let ask = json!({"type": "assistant", "timestamp": at(0), "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {}}]}});
        let end = json!({"type": "user", "timestamp": at(9_000), "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "Answered."}]},
                "toolUseResult": {"answers": {"Which color?": "Blue"}}});
        let rows = [ask, end];
        let into = Other {
            dialog: Some("t1".into()),
            ..other(8_000, 9_500)
        };
        let blue = |others: &[Other]| seek(&rows, sought("Blue", others)).unwrap();
        assert_eq!(blue(&[]), Some(9_000));
        assert_eq!(blue(std::slice::from_ref(&into)), None);
        assert_eq!(
            blue(&[other(8_000, 9_500)]),
            None,
            "by the background service"
        );
        // It names that dialog, which has this very answer.
        let named = Sought {
            dialog: Some("t1"),
            ..sought("Blue", &[into])
        };
        assert_eq!(seek(&rows, named).unwrap(), Some(9_000));
    }

    fn ended(tool: &str, id: &str, result: Value) -> [Value; 2] {
        let ask = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": id, "name": tool, "input": {}}]}});
        let mut end = json!({"type": "user", "timestamp": at(9), "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": "Answered."}]}});
        match result {
            Value::String(text) => end["message"]["content"][0]["content"] = json!(text),
            answers => end["toolUseResult"] = json!({ "answers": answers }),
        }
        [ask, end]
    }

    const NO: &str = "The user doesn't want to proceed with this tool use. To tell you how to \
                      proceed, the user said:\nNo, keep planning: smaller steps";
    const YES: &str = "User has approved your plan. You can now start coding.";

    fn named<'a>(text: &'a str, dialog: &'a str) -> Sought<'a> {
        Sought {
            dialog: Some(dialog),
            names: true,
            ..sought(text, &[])
        }
    }

    #[test]
    fn a_plans_result_is_a_reply_that_names_it_or_has_its_very_words() {
        for (result, text, is) in [
            (NO, "No, keep planning: smaller steps", true),
            (NO, "smaller steps", false),
            (NO, "no", false),
            (YES, "Go through the tests too", false),
            (YES, "Sure thing, but later", false),
            (YES, "no", false),
            (YES, "now", false),
        ] {
            let rows = ended(PLAN, "p1", json!(result));
            assert_eq!(found(&rows, text), is, "{text}");
        }
        // One that names no plan may still have approved it: never taken for it, nor sent again
        // for a while.
        let yes = ended(PLAN, "p1", json!(YES));
        let unsure = |sought| {
            let e = seek(&yes, sought).unwrap_err();
            assert!(e.to_string().contains(REPLY_UNSURE), "{e}");
        };
        unsure(sought("Yes, go ahead.", &[]));
        let late = Sought {
            doubt: false,
            ..sought("Yes, go ahead.", &[])
        };
        assert_eq!(seek(&yes, late).unwrap(), None);
        // Another reply was for that plan, so it has approved it.
        let to = |plan: &str| Other {
            named: Some(plan.into()),
            same_words: false,
            same_letters: false,
            ..other(0, 5)
        };
        let its = seek(&yes, sought("Yes, go ahead.", &[to("p1")]));
        assert_eq!(its.unwrap(), None);
        unsure(sought("Yes, go ahead.", &[to("p2")]));
        let ask = |text| seek(&yes, named(text, "p1"));
        assert_eq!(ask("Yes, go ahead with the plan.").unwrap(), Some(9));
        assert_eq!(ask("No, wait.").unwrap(), None);
        unsure(named("Looks right to me.", "p1"));
        unsure(named("Yes, but in smaller steps", "p1"));
        unsure(named("Go through the tests too", "p1"));
        // Not for ever, and not where the session was never given it.
        for (given, doubt) in [(true, false), (false, false), (false, true)] {
            let sought = Sought {
                given,
                doubt,
                ..named("Looks right to me.", "p1")
            };
            assert_eq!(seek(&yes, sought).unwrap(), None);
        }
        let never = Sought {
            given: false,
            ..named("Yes, go ahead.", "p1")
        };
        assert_eq!(seek(&yes, never).unwrap(), None);
        // What was queued behind it says more than the plan.
        let [ask, end] = yes.clone();
        let rows = [ask, end, queued(12, "Looks right to me.")];
        let at = seek(&rows, named("Looks right to me.", "p1"));
        assert_eq!(at.unwrap(), Some(12));
    }

    #[test]
    fn another_dialogs_result_is_not_the_reply_that_names_one() {
        let question = |answers| ended(crate::fleet::dialog::TOOL, "t1", answers);
        let blue = question(json!({"Which color?": "Blue"}));
        assert_eq!(seek(&blue, named("Blue", "t1")).unwrap(), Some(9));
        for other in ["t2", ""] {
            assert_eq!(seek(&blue, named("Blue", other)).unwrap(), None, "{other}");
            let no = ended(PLAN, "p1", json!(NO));
            let text = "No, keep planning: smaller steps";
            assert_eq!(seek(&no, named(text, other)).unwrap(), None, "{other}");
            let yes = ended(PLAN, "p1", json!(YES));
            assert_eq!(seek(&yes, named("Yes.", other)).unwrap(), None, "{other}");
        }
        // Without a name, the answer has to be all of it.
        let one_of = question(json!({"Which color?": "Blue", "Which size?": "Wide"}));
        assert!(!found(&one_of, "Blue"));
        assert_eq!(seek(&one_of, named("Blue", "t1")).unwrap(), Some(9));
        assert!(!found(&question(json!({"Go on?": "Yes!"})), "Yes"));
    }

    /// The same words from before the dialog was there are not a reply to it.
    #[test]
    fn a_reply_that_names_a_dialog_came_after_it() {
        for (tool, id) in [(PLAN, "p1"), (crate::fleet::dialog::TOOL, "t1")] {
            let [mut ask, _] = ended(tool, id, json!(NO));
            ask["timestamp"] = json!(at(10_000));
            for before in [queued(500, "yes"), typed(500, "yes")] {
                let mut rows = vec![before, ask.clone()];
                assert_eq!(seek(&rows, named("yes", id)).unwrap(), None);
                // It may have been sent before a dialog that it does not name.
                assert_eq!(seek(&rows, sought("yes", &[])).unwrap(), Some(500));
                rows.push(queued(15_000, "yes"));
                assert_eq!(seek(&rows, named("yes", id)).unwrap(), Some(15_000));
                // The older row stays that of the reply before.
                let sought = Sought {
                    others: vec![other(450, 600)],
                    ..named("yes", id)
                };
                assert_eq!(seek(&rows, sought).unwrap(), Some(15_000));
            }
        }
    }

    /// A reply that was for a dialog is in its result or, where Claude Code queued it, a message.
    #[test]
    fn a_reply_to_a_dialog_has_one_row_too() {
        let its = Other {
            named: Some("t1".into()),
            ..other(0, 2)
        };
        let answered = ended(
            crate::fleet::dialog::TOOL,
            "t1",
            json!({"Which color?": "Blue"}),
        );
        let late = |mut rows: Vec<Value>| {
            for r in rows.iter_mut().filter(|r| r["type"] == "user") {
                r["timestamp"] = json!(at(9_000));
            }
            rows
        };
        let blue = |rows: &[Value]| seek(rows, sought("Blue", std::slice::from_ref(&its)));
        assert_eq!(blue(&late(answered.to_vec())).unwrap(), None);
        assert_eq!(blue(&[queued(1, "Blue")]).unwrap(), None);
        let mut both = late(answered.to_vec());
        both.push(queued(9_500, "Blue"));
        assert_eq!(blue(&both).unwrap(), Some(9_500));
    }

    #[test]
    fn a_long_transcript_is_read_back_far_enough() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("t.jsonl");
        let filler =
            json!({"type": "assistant", "timestamp": at(9_000), "text": "x".repeat(1_000)});
        let mut all = format!("{}\n{}\n", typed(0, "Start"), queued(5_000, "yes"));
        for _ in 0..5_000 {
            all.push_str(&format!("{filler}\n"));
        }
        std::fs::write(&path, all).unwrap();
        let end = end_from(&path, T0 + 1_000).unwrap();
        let sought = Sought {
            since: T0 + 1_000,
            ..sought("yes", &[])
        };
        assert_eq!(sought.find(&end, None).unwrap(), Some(T0 + 5_000));
        let end = end_from(&path, T0 + 10_000).unwrap();
        assert!(end.len() < 3_000_000, "no more than needed");
    }
}
