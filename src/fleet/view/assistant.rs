//! The assistant in `pooltime view`: what the server's `/fleet/v1/assistant` routes answer, the
//! Assistant mode's state, keys and screen, the small additions to the session list, and the
//! text of `pooltime view assistant`.
//!
//! Everything here is inert unless the server has the assistant on ([`App::assistant_on`]): no
//! request is made and the list renders as it always did.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

mod asks;
mod block;
mod brief;
mod dialog;
mod first;
mod gate;
mod home;
mod images;
mod lenient;
mod line;
pub mod looks;
pub(super) mod once;
mod page;
mod parts;
mod reply;
pub(super) mod rich;
mod sends;
mod standing;
mod table;
mod todo;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use pooltime_plugin::Peek;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use super::app::{Action, App};
use super::input::Input;
use super::model::{age, pad, still_working, truncate, ProfileFilter, ViewMode, STILL_WORKING};
use super::newest::Place;
use super::ui::{safe_url, tone_color, AMBER, DARK_GREY, GREEN, GREY, LAVENDER, RED};
use crate::config::{Care, Level};
use crate::fleet::asking::list_mark;
use crate::fleet::guess;
use crate::fleet::looks::Look;
use crate::fleet::proto::{server_capability, ActivityKind, FleetSession, PrInfo, Snapshot};
use crate::fleet::server::assistant::stall::waiting_sentence;
use crate::fleet::server::assistant::store::AskedOf;
use crate::fleet::server::assistant::{own_folder, repo_project};
use block::{Fit, Frame};
use brief::{Brief, BriefIn, Rec};
use first::Ended;
pub use first::{ask_failed, AskEnd};
pub use home::Drawn;
use home::Key;
pub(in crate::fleet::view) use images::{after as images_after, tag_spans};
pub use images::{unread_image, Images};
use page::{Page, Section};
use reply::Reply;
use rich::{CardLines, Linker};
pub(super) use sends::{place, HOLD};
use sends::{Answered, Note, Returned};
pub use sends::{ALREADY, UNCONFIRMED};

/// Undo is only for a reply the assistant sent ("that was wrong" and `k` also for a
/// would-reply).
const SENT_KINDS: [&str; 2] = ["handled", "guessed"];
/// A session the assistant answered this recently says so in the list.
const ANSWERED_FOR: Duration = Duration::from_secs(10 * 60);
/// How long a failed fetch waits before the next try: in the mode, where it is shown, and
/// elsewhere, where it is not.
const RETRY_SHOWN: Duration = Duration::from_secs(5);
const RETRY_QUIET: Duration = Duration::from_secs(30);
/// After the project under the cursor vanished and the cursor landed on a neighbour, keys that
/// act on it ignore this long (unless the cursor is moved), so a key meant for the old one never
/// lands on the new one.
const DISPLACED_FOR: Duration = Duration::from_millis(1500);
/// The same on a project's page, for every key that acts, after the owner's own answer or `x`
/// moved the cursor on: they expect the move, so only a key held down is to be kept out. Longer
/// than a terminal waits before it repeats one (about 500 ms).
const OWN_MOVE_FOR: Duration = Duration::from_millis(600);
/// A key ignored on the page is ignored this much longer: more than the time between a held
/// key's repeats (30 to 90 ms), less than between two presses.
const REPEAT_GAP: Duration = Duration::from_millis(150);

/// Letters for a field that is gone are ignored until none came for this long: more than between two of a
/// slow hand.
const TYPING_GAP: Duration = Duration::from_millis(700);

/// What a letter is where it is no command, and at which item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Letters {
    Text(i64),
    /// To the y/n.
    Answer(i64),
}

/// How long the cursor rests on a decision of the page before its session is read: walking down
/// the list doesn't ask every machine.
const REST: Duration = Duration::from_millis(250);
/// How often the message of one question is fetched before nothing waits for it any more.
const TRIES: u8 = 3;
/// How many of the session's latest lines the card shows, and how many activity lines and
/// transcript entries it asks for (tool calls take entries, so it asks for more of those).
const CARD_RECENT: usize = 5;
pub const CARD_RECENT_FETCH: usize = 8;
pub const CARD_TRANSCRIPT_FETCH: u32 = 40;
/// An agree (`tab`) this soon after the card opened is dropped: a double press on the list
/// can't agree. On a project's page `tab` and `enter` are, also after the cursor moved on by
/// itself.
const AGREE_AFTER: Duration = Duration::from_millis(400);
/// Narrower than this, Recent takes less room for who and when.
const SLIM: usize = 60;
/// The card is laid out no wider than this, however wide the terminal: prose stays readable.
pub(super) const CARD_WIDTH: usize = 120;
/// Where the brief's text starts, after its labels (`Going on`, `Needs you`, …).
const LABEL_W: usize = 13;
/// What stands in the card for text the profile does not keep.
const NOT_KEPT: &str = "(text isn't kept for this profile)";
/// After a y/n was called off. ("Not sent" is said of an answer that failed.)
const NOTHING_SENT: &str = "nothing sent";
/// The rule on a card over what the decision itself doesn't need.
pub(super) const MORE_RULE: &str = " ── more ";
const LEVEL_WIDTH: usize = 9;
const CARE_WIDTH: usize = 7;
/// The levels in the order `l` steps through them.
const LEVELS: [Level; 5] = [
    Level::Off,
    Level::Watch,
    Level::Shadow,
    Level::Safe,
    Level::Autopilot,
];
const CARES: [Care; 3] = [Care::Strict, Care::Normal, Care::Relaxed];

// ---- what the routes answer (the parts the view uses) ----

/// One item of `GET /fleet/v1/assistant` (the server's store `Item`, read leniently).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AItem {
    pub id: i64,
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub name: String,
    pub level: Level,
    pub care: Care,
    /// `held`, `handled`, `guessed`, `would_reply` or `would_hold`.
    pub kind: String,
    #[serde(default)]
    pub stall: String,
    #[serde(default)]
    pub question: Option<String>,
    /// What was sent, or would have been.
    #[serde(default)]
    pub reply: Option<String>,
    #[serde(default)]
    pub created_at: u64,
    /// The stop of the session the item is about: another one means the session moved on.
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub resolution: Option<String>,
    /// Whether the item's profile keeps the session's text; when not, the text fields are what
    /// the server still had in memory (or none).
    #[serde(default = "yes")]
    pub text_stored: bool,
    #[serde(default)]
    pub suggested_answers: Vec<String>,
    /// Why it came to the owner (or was handled as it was).
    #[serde(default)]
    pub reason: String,
    /// A decision that is always the owner's (a hard limit or a permission prompt).
    #[serde(default)]
    pub always_ask: bool,
    /// What the judge found that says the same, where it cited anything.
    pub precedent: Option<String>,
    /// How sure the judge was: `high`, `medium` or `low`.
    #[serde(default)]
    pub confidence: Option<String>,
    /// The judge's brief for the owner (a newer server and agent; else the rule of thumb).
    /// Boxed: most items have none.
    #[serde(default)]
    pub brief: Option<Box<crate::fleet::proto::ItemBrief>>,
    /// What the owner did with the last like items (a newer server; open items only).
    #[serde(default)]
    pub habit: Option<Habit>,
    /// What the session has not given the owner yet, and whether it was asked for it (a newer
    /// server).
    #[serde(default)]
    pub ask: Option<Box<AAsk>>,
    /// It waits to be read again (a newer server).
    #[serde(default)]
    pub reread: bool,
    /// What there is to look at for it (a newer server).
    #[serde(default)]
    pub looks: Vec<Look>,
    /// What it asked, as the owner would read it there; `short` in a list.
    #[serde(default)]
    pub asked: Option<Box<AskedOf>>,
    /// When its message was written (Unix ms).
    #[serde(default)]
    pub asked_at: Option<u64>,
    /// What the session did since it asked.
    #[serde(default)]
    pub since: Option<crate::fleet::proto::SinceAsked>,
    /// Answered in the session itself: when and with what.
    #[serde(default)]
    pub answered: Option<crate::fleet::proto::SaidAt>,
    /// The owner put the job off: when and in what words.
    #[serde(default)]
    pub later: Option<crate::fleet::proto::SaidAt>,
    /// What was answered, by question (a newer server).
    #[serde(default)]
    pub answers: Vec<crate::fleet::dialog::DialogAnswer>,
    /// When the owner opened something of what there is to look at, and saw a job's steps.
    #[serde(default)]
    pub looked_at: Option<u64>,
    #[serde(default)]
    pub job_seen_at: Option<u64>,
    /// Why the assistant hasn't read it.
    #[serde(default)]
    pub unread: Option<Unread>,
    /// Each question of its open dialog can get an answer of its own.
    #[serde(default)]
    pub hook: bool,
}

/// Why an item was not read, and when it is tried next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Unread {
    pub why: String,
    pub next_at: Option<u64>,
    #[serde(rename = "final")]
    pub last: bool,
    pub failures: u32,
}

impl AItem {
    /// An item of the view's own (its `id` is below 0) for words to a session that asked nothing.
    fn of_session(id: i64, profile: &str, project: &str, session_id: &str, name: &str) -> AItem {
        AItem {
            id,
            profile: profile.to_owned(),
            session_id: session_id.to_owned(),
            project: project.to_owned(),
            name: name.to_owned(),
            level: Level::Watch,
            care: Care::Normal,
            kind: String::new(),
            stall: String::new(),
            question: None,
            reply: None,
            created_at: 0,
            fingerprint: String::new(),
            resolution: None,
            text_stored: true,
            suggested_answers: Vec::new(),
            reason: String::new(),
            always_ask: false,
            precedent: None,
            confidence: None,
            brief: None,
            habit: None,
            ask: None,
            reread: false,
            looks: Vec::new(),
            asked: None,
            asked_at: None,
            since: None,
            answered: None,
            answers: Vec::new(),
            later: None,
            looked_at: None,
            job_seen_at: None,
            unread: None,
            hook: false,
        }
    }
}

/// An item's `ask`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AAsk {
    #[serde(default, deserialize_with = "crate::fleet::ask::known")]
    pub missing: Vec<crate::fleet::ask::Missing>,
    /// `offered`, `barred`, `waiting`, `answered` or `unanswered`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub at: Option<u64>,
    /// Why it is `barred` (a newer server).
    #[serde(default, deserialize_with = "crate::fleet::ask::known_why")]
    pub why: Option<crate::fleet::ask::Refusal>,
}

/// What the owner did with the last like items: same profile, project, kind of stall and
/// to-check flag, within 60 days.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Habit {
    #[serde(default)]
    pub of: u32,
    #[serde(default)]
    pub dismissed: u32,
    #[serde(default)]
    pub answered: u32,
    #[serde(default)]
    pub top_reply: Option<String>,
    #[serde(default)]
    pub top_count: u32,
}

fn yes() -> bool {
    true
}

/// One line of `GET /fleet/v1/assistant/activity` (the parts the card uses).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Act {
    pub at: u64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub item_id: Option<i64>,
    #[serde(default)]
    pub by_owner: bool,
}

/// Who said a line of the card's Recent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Who {
    You,
    Session,
    /// A reply the assistant sent (the server tags it: `by_assistant`).
    Assistant,
    /// Another message of pooltime's (a note about a move, an undo).
    Pooltime,
    /// Another session or agent.
    Peer,
    /// Claude Code's news of a background task.
    Task,
}

impl Who {
    /// As Recent says it, in full and in a narrow pane.
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Who::You => ("you", "you"),
            Who::Session => ("session", "ses"),
            Who::Assistant => ("assistant", "ast"),
            Who::Pooltime => ("pooltime", "pt "),
            Who::Peer => ("message", "msg"),
            Who::Task => ("task", "tsk"),
        }
    }
}

/// A line of the session's own conversation, for the card's Recent.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    /// Unix milliseconds, when the transcript says.
    pub at: Option<u64>,
    pub who: Who,
    pub text: String,
}

/// The lines of a transcript page the card shows, oldest first: the owner's messages, the
/// session's text, and what others put in, each as whose it is and without its tags. Tool calls
/// and results, thinking, subagents, compactions and rows of Claude Code's own that tell the
/// owner nothing are left out.
pub fn said_lines(page: &crate::fleet::transcript::TranscriptPage) -> Vec<Said> {
    use crate::fleet::transcript::{self, Author, Block};
    use time::format_description::well_known::Rfc3339;
    page.entries
        .iter()
        .filter(|e| e.agent_id.is_none() && !e.meta && !e.compact_summary && e.compact.is_none())
        .filter_map(|e| {
            let user = match e.role.as_str() {
                "user" => true,
                "assistant" => false,
                _ => return None,
            };
            let text = if user {
                e.sent_text()
            } else {
                let texts = e.blocks.iter().filter_map(|b| match b {
                    Block::Text { text, .. } if !text.is_empty() => Some(text.as_str()),
                    _ => None,
                });
                texts.collect::<Vec<_>>().join("\n\n")
            };
            // Kept as written (the card shows the line it is about in full); Recent puts each
            // on one line.
            let text = text.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            let (who, text) = if !user {
                (Who::Session, text)
            } else if let Some(typed) = transcript::slash_command(&text)
                .filter(|_| e.is_prompt() && !e.is_typed() && !e.by_assistant)
            {
                (Who::You, typed)
            } else {
                match e.author(&text) {
                    Author::Person => (Who::You, text),
                    Author::Assistant => (Who::Assistant, text),
                    Author::Pooltime => (Who::Pooltime, text),
                    Author::Task => (Who::Task, transcript::task_news(&text)?),
                    Author::Peer => (Who::Peer, transcript::peer_words(&text)),
                    Author::Other => return None,
                }
            };
            let at =
                e.at.as_deref()
                    .and_then(|t| time::OffsetDateTime::parse(t, &Rfc3339).ok())
                    .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as u64);
            Some(Said { at, who, text })
        })
        .collect()
}

#[cfg(test)]
mod said_tests {
    use super::*;
    use crate::fleet::transcript::{Block, TranscriptEntry, TranscriptPage};

    /// Who and what Recent shows for a user row of `text` with this origin.
    fn shown(origin: Option<&str>, text: &str) -> Option<(Who, String)> {
        let entry = TranscriptEntry {
            role: "user".into(),
            origin: origin.map(str::to_owned),
            blocks: vec![Block::Text {
                text: text.into(),
                truncated: false,
            }],
            ..TranscriptEntry::default()
        };
        let page = TranscriptPage {
            entries: vec![entry],
            ..TranscriptPage::default()
        };
        said_lines(&page).pop().map(|s| (s.who, s.text))
    }

    #[test]
    fn only_the_owners_own_messages_are_theirs() {
        let news = "<task-notification>\n<task-id>t1</task-id>\n<status>completed</status>\n\
                    <summary>Background command \"Build\" completed</summary>\n</task-notification>";
        let peer = "<cross-session-message from=\"uds:/tmp/1.sock\" from-name=\"builder\">\n\
                    The build is &lt;out&gt;.\n</cross-session-message>";
        let command =
            "<command-message>ship</command-message>\n<command-name>/ship</command-name>\n\
                       <command-args>now</command-args>";
        for (origin, text, want) in [
            (None, "Use region B.", Some((Who::You, "Use region B."))),
            (
                Some("human"),
                "<div> is wrong",
                Some((Who::You, "<div> is wrong")),
            ),
            (
                Some("human"),
                "<system-reminder>\nx\n</system-reminder>\nUse region B.",
                Some((Who::You, "Use region B.")),
            ),
            (Some("human"), command, Some((Who::You, "/ship now"))),
            (
                Some("task-notification"),
                news,
                Some((Who::Task, "Background command \"Build\" completed")),
            ),
            (
                None,
                news,
                Some((Who::Task, "Background command \"Build\" completed")),
            ),
            (None, "<task-notification>x</task-notification>", None),
            (None, "<system-reminder>\nx\n</system-reminder>", None),
            (None, "<system-reminder>cut sho", None),
            (None, "<local-command-stdout>x</local-command-stdout>", None),
            (Some("scheduled"), "Go on.", None),
            (
                Some("peer"),
                peer,
                Some((Who::Peer, "builder: The build is <out>.")),
            ),
            (
                None,
                peer,
                Some((Who::Peer, "builder: The build is <out>.")),
            ),
            (Some("coordinator"), "Go on.", Some((Who::Peer, "Go on."))),
            (
                Some("human"),
                "[pooltime] This session moved from a to b.",
                Some((Who::Pooltime, "[pooltime] This session moved from a to b.")),
            ),
        ] {
            let got = shown(origin, text);
            let got = got.as_ref().map(|(w, t)| (*w, t.as_str()));
            assert_eq!(got, want, "{origin:?} {text}");
        }
        let ask = crate::fleet::ask::message(&[crate::fleet::ask::Missing::Why]).unwrap();
        assert_eq!(shown(Some("human"), &ask).unwrap().0, Who::Assistant);
    }

    #[test]
    fn what_the_owner_typed_stays_theirs_whatever_it_quotes() {
        let from = |source: Option<&str>, text: &str| {
            let entry = TranscriptEntry {
                role: "user".into(),
                origin: source.map(|_| "human".into()),
                prompt_source: source.map(str::to_owned),
                blocks: vec![Block::Text {
                    text: text.into(),
                    truncated: false,
                }],
                ..TranscriptEntry::default()
            };
            let page = TranscriptPage {
                entries: vec![entry],
                ..TranscriptPage::default()
            };
            said_lines(&page).pop().map(|s| (s.who, s.text))
        };
        let news = "<task-notification>\n<summary>Build failed</summary>\n</task-notification>";
        let asks = format!("{news}\nWhy did this fail?");
        for text in [
            "<task-notification> shows up in Recent",
            "<system-reminder> is in the text, why?",
            "<system-reminder>x</system-reminder> is what I see",
            "<command-name> tags are shown raw",
            "<agent-message from=\"a\"> is what it prints",
            "What does <task-notification> mean?",
            "[pooltime] is broken",
            asks.as_str(),
            news,
        ] {
            for source in ["typed", "queued"] {
                let want = Some((Who::You, text.to_owned()));
                assert_eq!(from(Some(source), text), want, "{source}");
            }
        }
        // With no record of who wrote it, by its shape.
        for text in [
            asks.as_str(),
            "[pooltime] is broken",
            "What does <task-notification> mean?",
            "<agent-message from=\"a\">x</agent-message> Is this right?",
        ] {
            assert_eq!(from(None, text), Some((Who::You, text.to_owned())));
        }
        let more = format!("{news}\nRead the output file to retrieve the result: /x/y.output");
        for text in [news, &more] {
            assert_eq!(
                from(None, text),
                Some((Who::Task, "Build failed".to_owned()))
            );
        }
        let shell = "<bash-input>git status</bash-input>";
        assert_eq!(
            from(None, shell),
            Some((Who::You, "! git status".to_owned()))
        );
        assert_eq!(from(None, "<bash-stdout>clean</bash-stdout>"), None);
        // What pooltime types into a session reads as typed there.
        let note = "[pooltime] This session moved from a to b.";
        assert_eq!(from(Some("typed"), note).unwrap().0, Who::Pooltime);
    }

    #[test]
    fn every_label_fits_its_column() {
        for who in [
            Who::You,
            Who::Session,
            Who::Assistant,
            Who::Pooltime,
            Who::Peer,
            Who::Task,
        ] {
            let (full, slim) = who.label();
            assert!(full.len() <= 9 && slim.len() == 3, "{full} {slim}");
        }
    }
}

/// What the card's own fetch brought back: the item as `GET items/{id}` has it now (a live
/// question for an item whose text isn't kept) and the session's latest activity. The tail of
/// its conversation comes on its own ([`App::assistant_card_transcript`]), so a slow machine
/// doesn't hold the rest up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardFetched {
    pub id: i64,
    pub item: Option<AItem>,
    /// Newest first, as the route gives it.
    pub recent: Vec<Act>,
}

/// What the event loop is asked to fetch for an open card ([`App::assistant_card_wanted`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardRequest {
    pub id: i64,
    pub session_id: String,
    pub profile: Option<String>,
    /// The machine the session shows on, for its transcript.
    pub machine: Option<String>,
    /// Whether to read the session's peek (not for a reply already sent: the card doesn't use
    /// it there).
    pub peek: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Budget {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub used_share: Option<f64>,
    #[serde(default)]
    pub allowance: f64,
    /// `ok` or `paused`.
    #[serde(default)]
    pub state: String,
}

/// `GET /fleet/v1/assistant`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Overview {
    pub paused: bool,
    #[serde(deserialize_with = "lenient::items")]
    pub needs_you: Vec<AItem>,
    #[serde(deserialize_with = "lenient::items")]
    pub to_check: Vec<AItem>,
    #[serde(deserialize_with = "lenient::items")]
    pub handled: Vec<AItem>,
    /// The jobs the owner put off, and what they answered in the session itself (a newer server).
    #[serde(deserialize_with = "lenient::items")]
    pub jobs: Vec<AItem>,
    #[serde(deserialize_with = "lenient::items")]
    pub answered: Vec<AItem>,
    pub judging: Vec<String>,
    pub budgets: Vec<Budget>,
    /// Each online session's levels (a newer server; empty from an older one).
    pub sessions: BTreeMap<String, SessionLevels>,
}

impl Overview {
    /// Every item of its lists.
    fn items(&self) -> impl Iterator<Item = &AItem> {
        (self.needs_you.iter())
            .chain(&self.to_check)
            .chain(&self.jobs)
            .chain(&self.handled)
            .chain(&self.answered)
    }

    fn items_mut(&mut self) -> impl Iterator<Item = &mut AItem> {
        (self.needs_you.iter_mut())
            .chain(&mut self.to_check)
            .chain(&mut self.jobs)
            .chain(&mut self.handled)
            .chain(&mut self.answered)
    }
}

/// A session's level in effect, its own stored level (none when it inherits) and its profile's
/// cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct SessionLevels {
    pub level: Level,
    #[serde(default)]
    pub stored: Option<Level>,
    #[serde(default)]
    pub max_level: Option<Level>,
    /// A newer server's: the care in effect.
    #[serde(default)]
    pub care: Option<Care>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Figures {
    pub shadow_matched: u32,
    pub shadow_differed: u32,
    pub sent: u32,
    /// Sent replies the owner confirmed (a newer server; an older one counted any left alone).
    pub kept: u32,
    pub undone: u32,
    pub wrong: u32,
    /// Sent replies nobody has reviewed yet (a newer server).
    pub unreviewed: u32,
}

/// A change of level the track record argues for: `{"raise": "safe"}` or `{"lower": "shadow"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Suggest {
    Raise(Level),
    Lower(Level),
}

/// One project of `GET /fleet/v1/assistant/projects`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ProjectRow {
    pub profile: String,
    pub project: String,
    /// The level in effect (capped by the profile's `max_level`).
    pub level: Level,
    pub care: Care,
    /// The project's own level as stored, which may be above the cap (a newer server; none
    /// when it has no level of its own).
    #[serde(default)]
    pub stored_level: Option<Level>,
    /// The profile's cap (a newer server).
    #[serde(default)]
    pub max_level: Option<Level>,
    #[serde(default)]
    pub figures: Figures,
    #[serde(default)]
    pub suggestion: Option<Suggest>,
    /// Where it stands and what moves in it, in a line each (a newer server and agent).
    #[serde(default)]
    pub overall: Option<String>,
    #[serde(default)]
    pub moving: Option<String>,
    /// When what they were written from was read (Unix ms).
    #[serde(default)]
    pub summary_at: Option<u64>,
    /// Something they would say changed since.
    #[serde(default)]
    pub summary_stale: bool,
}

/// What a fetch brought back.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    /// The brief's version it was asked at.
    pub version: u64,
    /// The request's number ([`Request::seq`]).
    pub seq: u64,
    /// The profile it was asked for; `None` is every profile.
    pub profile: Option<String>,
    pub overview: Overview,
    /// Left out when the fetch was for a list mode's header only.
    pub projects: Option<Vec<ProjectRow>>,
}

/// What the event loop is asked to fetch ([`App::assistant_wanted`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub version: u64,
    /// Counts the requests handed out: a setting the server stored shows in a fetch asked
    /// after that ([`App::assistant_setting_stored`]).
    pub seq: u64,
    pub profile: Option<String>,
    pub projects: bool,
    pub since: u64,
}

/// What a level or care setting applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Project { profile: String, project: String },
    Session(String),
}

// ---- the mode's state ----

/// A row the cursor can rest on, by identity (so a refresh keeps it): on the first screen a
/// project of a profile; on a project's page a to-do, a decision, a section or a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sel {
    Project(String, String),
    Item(i64),
    /// By its number on the open page.
    Todo(u64),
    Section(Section),
    Session(String),
}

/// Where what is typed goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    /// The owner's own words for a decision, at its marked question, or for a session.
    Say(i64),
    /// The note of a "that was wrong".
    Note,
    /// The owner's own words, or a note, at the open question of a decision's dialog.
    Dialog(i64),
    /// The line at the bottom of the page: new work in its project.
    Start,
}

/// ctrl+s, which leaves the mode wherever it is pressed.
fn leaves_mode(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('s') && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// A "that was wrong" note being typed, under what it is about.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Compose {
    id: i64,
    text: Input,
}

/// The footer's picker for a level or a care: nothing is sent until `enter`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Picker {
    scope: Scope,
    /// What the footer names: the project, or "project · session".
    label: String,
    /// `Some(cap)` for a level (values above the cap can't be picked), `None` for a care.
    cap: Option<Level>,
    /// Where it stands, in [`LEVELS`] or [`CARES`].
    at: usize,
    /// Where it stood when opened: what the footer calls "Now".
    was: usize,
}

impl Picker {
    fn len(&self) -> usize {
        if self.cap.is_some() {
            LEVELS.len()
        } else {
            CARES.len()
        }
    }

    fn allowed(&self, at: usize) -> bool {
        self.cap.is_none_or(|cap| LEVELS[at] <= cap)
    }

    /// One step left or right, past the values above the cap, wrapping.
    fn step(&mut self, delta: isize) {
        let n = self.len() as isize;
        let mut at = self.at as isize;
        for _ in 0..n {
            at = (at + delta).rem_euclid(n);
            if self.allowed(at as usize) {
                break;
            }
        }
        self.at = at as usize;
    }
}

/// An answer the server wanted a second thought about (a 409 that `force` overrides): `y` sends
/// it past that. Nothing else is asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Confirm {
    id: i64,
    /// "project · session", so the prompt says which answer it is.
    label: String,
    text: String,
    reason: String,
}

#[derive(Default)]
pub struct State {
    pub overview: Option<Overview>,
    /// The Projects rows as shown: as fetched, with the settings sent and not yet fetched.
    pub projects: Vec<ProjectRow>,
    /// The Projects rows as last fetched.
    fetched_projects: Vec<ProjectRow>,
    /// "Handled since": what the handled count and its clock time start from.
    pub since: u64,
    /// Whether the assistant was on at some point (so `since` is worth saving).
    pub seen: bool,
    /// (version, profile, with projects) of the last answer.
    fetched: Option<(u64, Option<String>, bool)>,
    in_flight: bool,
    retry_at: Option<Instant>,
    sel: Option<Sel>,
    idx: usize,
    /// The projects in the order they are shown, worked out on entering the first screen.
    home_order: Vec<Key>,
    /// The order waits for the first fetch of what is shown.
    home_stale: bool,
    /// The open project page.
    page: Option<Page>,
    /// The owner's answers that are held, on their way or just sent, oldest first.
    answered: Vec<Answered>,
    /// The answers that did not go through, by item: kept until sent again or cleared, also
    /// after the page is left.
    returned: BTreeMap<i64, Returned>,
    /// The words that are queued on a session's machine, oldest first.
    notes: Vec<Note>,
    /// How many notes there were: what the next one is told by.
    note_ids: u64,
    /// The machine each session was last listed on, by session id.
    last_on: HashMap<String, String>,
    /// Where each session listed now is, by the server's newest list. The snapshot isn't that: it
    /// may be older ([`App::sessions_passed`]) and has changes the server didn't confirm yet.
    places: HashMap<String, Place>,
    /// What came of asking a session first, by item, until the lists show it.
    ended: BTreeMap<i64, Ended>,
    /// Answers to ask the server about: nobody confirmed them.
    settle: Vec<(i64, String)>,
    /// How many answers the owner gave in each project since the view opened, and when first.
    tally: HashMap<Key, (usize, u64)>,
    /// Items just taken off the list, until a fetch asked after that says so.
    off: HashMap<i64, u64>,
    /// The row under the mouse.
    pub hover: Option<Sel>,
    compose: Option<Compose>,
    /// The answers and words that were not sent yet, by item: they stay with their decision
    /// wherever the cursor goes, also after the page is left.
    replies: BTreeMap<i64, Reply>,
    /// The same for decisions that are a dialog.
    fills: BTreeMap<i64, dialog::Fill>,
    /// Until when `enter` is ignored on a dialog, after the cursor came to it by itself.
    arrived: Option<Instant>,
    /// What the owner saw of a decision (`true`: its job's steps), to tell the server.
    saw: Vec<(i64, bool)>,
    /// The images in what the owner writes to an item, by the numbers of their tags; and those on
    /// a project's line.
    images: HashMap<i64, Images>,
    start_images: HashMap<home::Key, Images>,
    /// The jobs whose steps were seen here, and when.
    jobs_seen: HashMap<i64, u64>,
    /// The item that stands for each session the owner wrote to that asked nothing.
    says: HashMap<String, i64>,
    /// What is written on each project's line and not started, also after its page is left.
    starts: HashMap<Key, Input>,
    /// Where what is typed goes; none while keys are commands.
    field: Option<Field>,
    /// Where keys would type with no field open.
    spare: Input,
    /// `esc` was pressed on words that were not sent: the next one leaves them.
    leaving: bool,
    /// `/` was pressed on the first screen, which has no line: what is typed on is no command
    /// until `enter`, `esc` or an arrow, and the footer says where `/` works.
    slash: bool,
    /// `enter` just went on to the next question, or started new work: another is dropped until
    /// then, and says this.
    enter_after: Option<(Instant, &'static str)>,
    /// What letters were after the last key, or in the last frame.
    letters: std::cell::Cell<Option<Letters>>,
    /// They stopped being that by themselves: until when a letter does nothing, which each one puts off
    /// ([`TYPING_GAP`]), and what it says then.
    hush: std::cell::Cell<Option<(Instant, &'static str)>>,
    /// The letter that answered the y/n, and until when it does nothing more, as it may still be held.
    spent: Option<(Instant, char)>,
    /// What the owner last saw of each decision's dialog ([`dialog::Saw`]).
    shown: HashMap<i64, dialog::Saw>,
    /// Until when an `enter` is the second press of one that took a completion.
    took: Option<Instant>,
    confirm: Option<Confirm>,
    /// Until when keys that act at once are ignored ([`DISPLACED_FOR`]).
    guard_until: Option<Instant>,
    /// Sessions the owner took over, as the server last said.
    driving: HashSet<String>,
    /// The item card that is open.
    card: Option<Card>,
    /// Settings sent from the picker that no fetch has shown yet, one per PUT, oldest first:
    /// the Projects rows, an open card and the next `l`, `L` or `c` show them in place of what
    /// was last fetched.
    sent: Vec<Sent>,
    /// Requests handed out so far ([`Request::seq`]).
    asked: u64,
    /// Fetch again whatever the brief's version says: a setting was stored, or failed.
    refetch: bool,
    /// The level or care picker open in the footer.
    picker: Option<Picker>,
    /// What the last setting stored did, in the footer until the next key in the mode.
    said: Option<String>,
    /// What a waiting item's session said it waits on, as the item's card's peek found it:
    /// its row says so too. By item, so a newer item of the session starts afresh.
    waits_on: HashMap<i64, &'static str>,
    /// What came of opening what there is to look at, by item, while the view runs.
    looked: HashMap<i64, looks::Looked>,
    /// What was asked, whole: a list has only the short parts. By item, with its fingerprint.
    whole: HashMap<i64, (String, Box<AskedOf>)>,
    /// The answers the last frame showed ([`gate::Frame`]).
    frame: std::cell::RefCell<Option<gate::Frame>>,
    /// `enter` reads on first: not all that it would send is in sight.
    reads_on: std::cell::Cell<bool>,
    /// What of the questions of the decision under the cursor was on screen, by their number.
    read: std::cell::RefCell<HashMap<(i64, usize), gate::Read>>,
    /// The paths that were new when the owner looked at a changed decision again, by item.
    news: HashMap<i64, Vec<String>>,
    /// The clock keys and footers read the time by in tests (a frame is drawn at a fixed time).
    #[cfg(test)]
    pub clock: Option<u64>,
}

/// One PUT of a level or care for a scope (see [`State::sent`]).
#[derive(Clone, Debug, PartialEq)]
struct Sent {
    scope: Scope,
    /// What the picker named: the project, or "project · session".
    label: String,
    level: Option<Level>,
    care: Option<Care>,
    /// What the picker opened on, for "(was watch)".
    was_level: Option<Level>,
    was_care: Option<Care>,
    /// The level in effect when it was sent: a level sent above it looks again at what is
    /// listed (the server does, [`App::assistant_setting_said`]).
    was_effective: Option<Level>,
    /// The server stored it: the first fetch with projects numbered this or later shows it.
    /// `None` while the PUT is out.
    shown_from: Option<u64>,
}

impl Sent {
    /// Whether this is the PUT out for `scope` with `level` and `care`. Its answer is matched
    /// by what it sent: one from a PUT whose entry is gone finds nothing, or an identical PUT,
    /// where marking either is the same.
    fn is_out(&self, scope: &Scope, level: Option<Level>, care: Option<Care>) -> bool {
        self.shown_from.is_none()
            && self.scope == *scope
            && self.level == level
            && self.care == care
    }
}

/// An open item card: which item, and what its own fetch brought. A project's page keeps one
/// for the decision under its cursor, drawn small (`full` off).
#[derive(Clone, Debug, PartialEq)]
struct Card {
    id: i64,
    /// Shown whole, over the page.
    full: bool,
    /// When it was made: a page's reads its session after [`REST`].
    since: Instant,
    /// The item as `GET items/{id}` has it now (see [`CardFetched`]).
    fetched: Option<AItem>,
    /// The session's latest activity, newest first.
    recent: Vec<Act>,
    /// The tail of the session's conversation, oldest first (see [`CardFetched::transcript`]).
    transcript: Option<Vec<Said>>,
    /// The session as its machine reads it now: its open question with the options and their
    /// descriptions, and its latest message. `None` until it lands, or when it couldn't be read.
    peek: Option<Peek>,
    /// Whether the card's fetch was handed out.
    requested: bool,
    /// Whether that is back, and the message ([`message_key`]) it was for.
    landed: bool,
    asked_for: Option<MessageKey>,
    /// How many of them came without it, and that nothing waits for it any more.
    tries: u8,
    failed: bool,
    /// The session's conversation was asked for and has not come.
    loading: bool,
    /// How many lines of the body are scrolled off the top (short terminals).
    scroll: usize,
    /// The owner scrolled it; until then a job opens at its steps.
    moved: bool,
    /// It was opened for its question: until it is scrolled it starts there.
    to_ask: bool,
    /// When it opened from the list: an agree this soon after is dropped ([`AGREE_AFTER`]).
    opened: Option<Instant>,
}

/// Which message asks: of which question, and when it was written.
type MessageKey = (String, Option<u64>);

/// The message of `i` where a list has only its short parts.
fn message_key(i: &AItem) -> Option<MessageKey> {
    let asked = i.asked.as_deref().filter(|a| a.short)?;
    Some((i.fingerprint.clone(), asked.at))
}

/// How the message that asks stands, which lists don't have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reads {
    Here,
    /// Its fetch is not back.
    Waits,
    /// It can't be had.
    Failed,
}

impl Card {
    fn new(id: i64) -> Card {
        Card {
            id,
            full: false,
            since: Instant::now(),
            fetched: None,
            recent: Vec::new(),
            transcript: None,
            peek: None,
            requested: false,
            landed: false,
            asked_for: None,
            tries: 0,
            failed: false,
            loading: false,
            scroll: 0,
            moved: false,
            to_ask: false,
            opened: None,
        }
    }
}

impl State {
    /// The level last sent for `scope` that no fetch has shown yet.
    fn sent_level(&self, scope: &Scope) -> Option<Level> {
        self.sent
            .iter()
            .rev()
            .filter(|s| s.scope == *scope)
            .find_map(|s| s.level)
    }

    /// [`State::sent_level`] once the server stored it: items show a level only then (the
    /// project's row shows it on its way).
    fn stored_level(&self, scope: &Scope) -> Option<Level> {
        self.sent
            .iter()
            .rev()
            .filter(|s| s.scope == *scope && s.shown_from.is_some())
            .find_map(|s| s.level)
    }

    /// Whether a level sent for `scope` is still on its way.
    fn level_out(&self, scope: &Scope) -> bool {
        self.sent
            .iter()
            .any(|s| s.scope == *scope && s.level.is_some() && s.shown_from.is_none())
    }

    /// The care last sent for `scope` that no fetch has shown yet.
    fn sent_care(&self, scope: &Scope) -> Option<Care> {
        self.sent
            .iter()
            .rev()
            .filter(|s| s.scope == *scope)
            .find_map(|s| s.care)
    }

    /// Note a setting being sent, and show it in its project's row at once.
    fn send(&mut self, sent: Sent) {
        self.sent.push(sent);
        self.show_sent();
    }

    /// The Projects rows as the settings sent make them: a project's level is stored as sent
    /// and in effect up to its profile's cap (the pause shows when drawn), as the server does.
    fn show_sent(&mut self) {
        self.projects = self.fetched_projects.clone();
        for s in &self.sent {
            let Scope::Project { profile, project } = &s.scope else {
                continue;
            };
            let Some(p) = self
                .projects
                .iter_mut()
                .find(|p| p.profile == *profile && p.project == *project)
            else {
                continue;
            };
            if let Some(l) = s.level {
                p.stored_level = Some(l);
                p.level = p.max_level.map_or(l, |max| l.min(max));
            }
            if let Some(c) = s.care {
                p.care = c;
            }
        }
    }

    /// Forget everything fetched, as when the server turns the assistant off.
    /// The owner's words stay: an answer held until now comes back, one on its way is still
    /// followed.
    pub fn reset(&mut self) {
        self.give_back_held();
        self.stop_writing();
        *self = State {
            answered: std::mem::take(&mut self.answered),
            returned: std::mem::take(&mut self.returned),
            notes: std::mem::take(&mut self.notes),
            note_ids: self.note_ids,
            last_on: std::mem::take(&mut self.last_on),
            places: std::mem::take(&mut self.places),
            replies: std::mem::take(&mut self.replies),
            fills: std::mem::take(&mut self.fills),
            saw: std::mem::take(&mut self.saw),
            jobs_seen: std::mem::take(&mut self.jobs_seen),
            images: std::mem::take(&mut self.images),
            start_images: std::mem::take(&mut self.start_images),
            says: std::mem::take(&mut self.says),
            starts: std::mem::take(&mut self.starts),
            tally: std::mem::take(&mut self.tally),
            since: self.since,
            seen: self.seen,
            looked: std::mem::take(&mut self.looked),
            // Request numbers only grow: an answer to one asked before is never taken for one
            // asked after.
            asked: self.asked,
            #[cfg(test)]
            clock: self.clock,
            ..State::default()
        };
    }

    /// A newer status line: what the last setting did no longer shows.
    pub(super) fn said_yields(&mut self) {
        self.said = None;
    }

    /// Leaving the mode: nothing asked carries over, what is held goes now, and answers that were
    /// not sent stay with their decisions.
    pub fn leave(&mut self) {
        self.hurry();
        self.asks_read();
        self.page = None;
        self.hover = None;
        self.picker = None;
        self.said_yields();
        self.card = None;
        self.compose = None;
        self.confirm = None;
        self.stop_writing();
        self.guard_until = None;
        self.slash = false;
    }

    /// A confirmation to send anyway is waiting for `y` or `n`.
    pub fn confirming(&self) -> bool {
        self.confirm.is_some()
    }

    /// [`picks`] for the open card's item, with the reply its brief `b` recommends
    /// ([`with_rec`]).
    fn card_picks(
        &self,
        i: &AItem,
        open: Option<&Open>,
        b: Option<&Brief>,
    ) -> (Vec<String>, Source) {
        let (list, source) = picks(i, self.card.as_ref().and_then(|c| c.peek.as_ref()), open);
        (with_rec(list, source, b), source)
    }

    /// Whether something is being typed: every key is text then.
    pub fn writing(&self) -> bool {
        self.field.is_some()
    }

    /// Whether an item card is open, over its project's page.
    pub fn card_open(&self) -> bool {
        self.card.as_ref().is_some_and(|c| c.full)
    }

    /// The decision the open card, or the page's cursor, is on.
    #[cfg(test)]
    pub fn card_id(&self) -> Option<i64> {
        self.card.as_ref().map(|c| c.id)
    }

    /// How far the card's body is scrolled.
    pub fn card_scroll(&self) -> usize {
        self.card.as_ref().map_or(0, |c| c.scroll)
    }

    /// The same as `card` is drawn on `rows`: where it starts until it is scrolled.
    pub fn card_at(&self, card: &CardLines, rows: usize) -> usize {
        let moved = self.card.as_ref().is_none_or(|c| c.moved);
        let start = card.start.filter(|_| !moved && card.len() > rows);
        start.unwrap_or_else(|| self.card_scroll())
    }

    /// Put what was asked, as its item's own fetch brought it, where the list has only the short parts.
    /// Another message under the cursor is fetched anew.
    fn fill_asked(&mut self) {
        let Some(ov) = self.overview.as_mut() else {
            return;
        };
        self.whole.retain(|id, _| ov.items().any(|i| i.id == *id));
        for i in ov.items_mut() {
            let short = i.asked.as_mut().filter(|a| a.short);
            let Some((asked, (print, whole))) = short.zip(self.whole.get(&i.id)) else {
                continue;
            };
            if *print == i.fingerprint && whole.at == asked.at {
                asked.text.clone_from(&whole.text);
                asked.dialog.clone_from(&whole.dialog);
                asked.short = false;
            }
        }
    }

    /// Whether to fetch the message of the card's item again, which isn't here: that of another
    /// question at once, and the same one a few times more, with another list (`listed`).
    fn message_again(&mut self, listed: bool) {
        let ov = self.overview.as_ref();
        let Some(c) = self.card.as_mut() else {
            return;
        };
        let item = ov.and_then(|ov| ov.items().find(|i| i.id == c.id));
        let Some(key) = item.and_then(message_key) else {
            (c.tries, c.failed) = (0, false);
            return;
        };
        if !c.landed {
            return;
        }
        if c.asked_for.as_ref() != Some(&key) {
            (c.tries, c.failed, c.requested) = (0, false, false);
        } else if listed && c.tries < TRIES {
            c.requested = false;
        }
    }

    /// How the message of `i` stands.
    fn reads(&self, i: &AItem) -> Reads {
        let card = self.card.as_ref().filter(|c| c.id == i.id);
        match (message_key(i), card) {
            (Some(_), Some(c)) if c.failed => Reads::Failed,
            (Some(_), Some(_)) => Reads::Waits,
            _ => Reads::Here,
        }
    }

    /// The card's item as the lists have it now, with what the card's own fetch adds (the live
    /// question of an item whose text isn't kept). `None` once the item is no longer listed:
    /// answered, dismissed or replaced.
    fn card_item(&self) -> Option<AItem> {
        let card = self.card.as_ref()?;
        let Some(ov) = &self.overview else {
            return card.fetched.clone();
        };
        let mut item = ov.items().find(|i| i.id == card.id)?.clone();
        if let Some(f) = &card.fetched {
            if item.question.is_none() {
                item.question.clone_from(&f.question);
            }
            if item.suggested_answers.is_empty() {
                item.suggested_answers.clone_from(&f.suggested_answers);
            }
            if item.reason.is_empty() {
                item.reason.clone_from(&f.reason);
            }
            if item.reply.is_none() {
                item.reply.clone_from(&f.reply);
            }
            if item.looks.is_empty() {
                item.looks.clone_from(&f.looks);
            }
        }
        Some(item)
    }
}

/// A reply the assistant sent, at a level that sends, that has not been undone: the card
/// offers `u` and `w` for it.
fn sent_and_open(i: &AItem) -> bool {
    SENT_KINDS.contains(&i.kind.as_str())
        && i.level.sends()
        && i.resolution.as_deref() != Some("undone")
}

/// A reply the assistant sent and that is not undone, or an open would-reply: `k` confirms it
/// (kept, or "would have been right") and `w` calls it wrong.
fn reviewable(i: &AItem) -> bool {
    sent_and_open(i) || (i.kind == "would_reply" && i.resolution.is_none())
}

/// The questions of the session's open question prompt, as the card's peek read them (none
/// when it hasn't landed, couldn't be read or the session has none open).
fn asked(peek: Option<&Peek>) -> &[pooltime_plugin::Question] {
    peek.and_then(|p| p.question.as_ref())
        .map_or(&[], |q| q.questions.as_slice())
}

/// Where the answers that the numbers tick come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// The session's own options, listed as the session asked them.
    Options,
    /// The assistant's suggested answers.
    Suggested,
    /// Fixed replies for the kind of stall ([`ready_made`]).
    ReadyMade,
}

/// What `1`-`9` tick on a decision, and where they come from: the session's options
/// when it asks one question, picking one answer, and every suggested answer is one of them;
/// else the suggested answers; else, with neither, the ready-made replies for the kind of stall
/// (`open`: what the session has open). None for a reply already sent. `peek` is the card's
/// peek, used only when it is this item's ([`item_peek`]).
fn picks(i: &AItem, peek: Option<&Peek>, open: Option<&Open>) -> (Vec<String>, Source) {
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return (Vec::new(), Source::Suggested);
    }
    let labels: Vec<String> = match asked(item_peek(i, peek)) {
        [q] if !q.multi_select => q.options.iter().map(|o| o.label.clone()).collect(),
        _ => Vec::new(),
    };
    if !labels.is_empty() {
        let keys: Vec<String> = labels.iter().map(|l| answer_key(l)).collect();
        if i.suggested_answers
            .iter()
            .all(|a| keys.contains(&answer_key(a)))
        {
            return (labels.into_iter().take(9).collect(), Source::Options);
        }
    }
    if !i.suggested_answers.is_empty() || !asked(item_peek(i, peek)).is_empty() {
        return (
            i.suggested_answers.iter().take(9).cloned().collect(),
            Source::Suggested,
        );
    }
    (ready_made(i, open), Source::ReadyMade)
}

/// The numbered answers with the reply brief `b` recommends: first, when it is none of them
/// (not for the session's own options, which keep its numbers), and then without the ready-made
/// reply the rule of thumb would have given in its place. Where it recommends leaving it, an answer
/// that says no more than that (`Wait …`, or its title) is not one: `tab` is.
fn with_rec(mut list: Vec<String>, source: Source, b: Option<&Brief>) -> Vec<String> {
    if let (Some(b), true) = (b, source != Source::Options) {
        if matches!(b.rec.under(), Rec::Leave(_)) {
            let bare = |t: &str| answer_key(t).trim_end_matches('.').to_owned();
            let title = b.topic.as_deref().map(bare);
            list.retain(|a| {
                let first = a
                    .split(|c: char| !c.is_alphanumeric())
                    .find(|w| !w.is_empty());
                let waits = first.is_some_and(|w| w.eq_ignore_ascii_case("wait"));
                !waits && Some(bare(a)) != title
            });
        }
    }
    let Some(Brief { rec, rule_say, .. }) = b else {
        return list;
    };
    let Rec::Say(r) = rec.under() else {
        return list;
    };
    let key = answer_key(r);
    if source == Source::Options || list.iter().any(|a| answer_key(a) == key) {
        return list;
    }
    if let (Source::ReadyMade, Some(rs)) = (source, rule_say) {
        let rule_key = answer_key(rs);
        list.retain(|a| answer_key(a) != rule_key);
    }
    list.insert(0, r.clone());
    list.truncate(9);
    list
}

/// The card's peek when it is about this item, else `None`: never for a reply already sent;
/// not when the owner has written to the session since the item was made (the session has
/// moved on); and, for a question stall, only while the session has a question open.
fn item_peek<'a>(i: &AItem, peek: Option<&'a Peek>) -> Option<&'a Peek> {
    peek.filter(|p| {
        !SENT_KINDS.contains(&i.kind.as_str())
            && p.last_user_at.is_none_or(|t| t <= i.created_at)
            && (i.stall != "question" || p.question.is_some())
    })
}

/// What a session has left open, as the snapshot shows it now: its open and draft pull requests
/// and the work it started that still runs. Read live, so a row follows CI as it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Open {
    prs: Vec<PrInfo>,
    /// `activity.label` without its "waiting on " ("1 monitor", "2 subagents").
    running: Option<String>,
    /// What the session said it waits on ("CI", "the checks", "the merge queue"), when known:
    /// from its status line, or from a card's peek of it.
    waits_on: Option<&'static str>,
}

impl Open {
    fn prs(&self) -> &[PrInfo] {
        &self.prs
    }

    /// What `s` has open: its open and draft PRs (its PR badge when the list has none) and its
    /// background work.
    fn of(s: &FleetSession) -> Open {
        let open =
            |state: &str| state.eq_ignore_ascii_case("open") || state.eq_ignore_ascii_case("draft");
        let mut prs: Vec<PrInfo> = s
            .info
            .prs
            .iter()
            .filter(|p| open(&p.state))
            .cloned()
            .collect();
        if s.info.prs.is_empty() {
            if let Some(b) = s.info.pr.as_ref().filter(|b| open(&b.state)) {
                prs.push(PrInfo {
                    number: b.number,
                    url: b.url.clone(),
                    state: b.state.to_lowercase(),
                    ..PrInfo::default()
                });
            }
        }
        let running = s
            .info
            .activity
            .as_ref()
            .filter(|a| a.kind == ActivityKind::Background)
            .map(|a| {
                let label = a.label.trim();
                let label = label.strip_prefix("waiting on ").unwrap_or(label).trim();
                if label.is_empty() {
                    "background work".to_owned()
                } else {
                    label.to_owned()
                }
            });
        let waits_on = [&s.info.detail, &s.info.needs]
            .into_iter()
            .flatten()
            .find_map(|t| waiting_sentence(t))
            .map(|w| w.1);
        Open {
            prs,
            running,
            waits_on,
        }
    }

    /// The PR `b` opens: the first open one, else the first draft, with a plain web link.
    fn pr_to_open(&self) -> Option<&PrInfo> {
        let open = self.prs.iter().filter(|p| !is_draft(p));
        let draft = self.prs.iter().filter(|p| is_draft(p));
        open.chain(draft).find(|p| safe_url(&p.url))
    }

    /// [`Open::pr_to_open`]'s link.
    fn url(&self) -> Option<String> {
        self.pr_to_open().map(|p| p.url.clone())
    }

    /// The short tail of a row that asks something: `#431 open`, `3 PRs`, or the running work.
    fn short(&self) -> Option<String> {
        match self.prs.as_slice() {
            [] => self.running.as_ref().map(|r| format!("still running: {r}")),
            [p] => Some(format!("#{} {}", p.number, pr_state(p))),
            many => Some(format!("{} PRs", many.len())),
        }
    }

    /// The tail of a waiting row: its PR and how the checks stand (`#88 checks passed`).
    fn checks(&self) -> Option<String> {
        match self.prs.as_slice() {
            [] => None,
            [p] => Some(match checks_short(p) {
                Some(c) => format!("#{} {c}", p.number),
                None => format!("#{} {}", p.number, pr_state(p)),
            }),
            many => Some(format!("{} PRs", many.len())),
        }
    }
}

fn is_draft(p: &PrInfo) -> bool {
    p.state.eq_ignore_ascii_case("draft")
}

/// `open` or `draft`.
fn pr_state(p: &PrInfo) -> &'static str {
    if is_draft(p) {
        "draft"
    } else {
        "open"
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// How a PR's checks stand, short: `checks passed`, `2 checks failed`, `checks running`; none
/// when it has no checks.
fn checks_short(p: &PrInfo) -> Option<String> {
    if p.checks_failed > 0 {
        Some(format!(
            "{} failed",
            plural(p.checks_failed, "check", "checks")
        ))
    } else if p.checks_pending > 0 {
        Some("checks running".to_owned())
    } else if p.checks_passed > 0 {
        Some("checks passed".to_owned())
    } else {
        None
    }
}

/// How a PR's checks stand, for the card: `14 checks passed`, `3 of 11 checks running`.
fn checks_long(p: &PrInfo) -> Option<String> {
    let total = p.checks_passed + p.checks_failed + p.checks_pending;
    if p.checks_failed > 0 {
        Some(format!("{} of {total} checks failed", p.checks_failed))
    } else if p.checks_pending > 0 {
        Some(format!("{} of {total} checks running", p.checks_pending))
    } else if p.checks_passed > 0 {
        Some(format!(
            "{} passed",
            plural(p.checks_passed, "check", "checks")
        ))
    } else {
        None
    }
}

/// A to-check loose end's row text, from what its session has open now (`None`: the session
/// isn't in the snapshot).
fn left_open_text(open: Option<&Open>) -> String {
    let Some(o) = open else {
        return "Left something open".to_owned();
    };
    let pr = match o.prs.as_slice() {
        [] => None,
        [p] if is_draft(p) => Some(format!("#{} draft", p.number)),
        [p] => Some(match checks_short(p) {
            Some(c) => format!("#{} open · {c}", p.number),
            None => format!("#{} open", p.number),
        }),
        many => {
            let failed = many.iter().filter(|p| p.checks_failed > 0).count();
            Some(if failed > 0 {
                format!("{} PRs · {failed} with failed checks", many.len())
            } else {
                format!("{} PRs", many.len())
            })
        }
    };
    match (pr, &o.running) {
        (Some(pr), Some(r)) => format!("Left open: {pr} · still running: {r}"),
        (Some(pr), None) => format!("Left open: {pr}"),
        (None, Some(r)) => format!("Still running: {r}"),
        (None, None) => "Left something open".to_owned(),
    }
}

/// The item carries a question of the session's own.
fn has_question(i: &AItem) -> bool {
    i.question.as_deref().is_some_and(|q| !q.trim().is_empty())
}

/// Why the item is here, in terms of the session.
fn why_here(i: &AItem, open: Option<&Open>) -> &'static str {
    let none = Open::default();
    let o = open.unwrap_or(&none);
    let (pr, run) = (!o.prs.is_empty(), o.running.is_some());
    let why = match i.stall.as_str() {
        "loose_ends" if has_question(i) => match (pr, run) {
            (true, _) => {
                "the session stopped on a question for you, with a pull request still open."
            }
            (false, true) => "the session stopped on a question for you, with work still running.",
            _ => "the session stopped on a question for you.",
        },
        "loose_ends" => match (pr, run) {
            (true, true) => {
                "the session stopped with a pull request open and work still running. It asked \
                 you nothing."
            }
            (true, false) => {
                "the session stopped with a pull request still open. I found no question for you."
            }
            (false, true) => {
                "the session stopped with work still running. I found no question for you."
            }
            (false, false) => {
                "the session stopped with something left open. I found no question for you."
            }
        },
        "waiting" => "the session is waiting for something and has no way to hear about it.",
        "offer" => "the session stopped on an offer.",
        "silent_end" => "the session stopped after an error, with work left.",
        "buried_ask" => "it asked you something and didn't wait for the answer.",
        "permission" => "the session needs your OK to go on.",
        _ => "the session stopped on a question for you.",
    };
    why
}

/// The one line on levels a card at `watch` adds (in its Notes).
const AT_WATCH: &str = "At watch I only list things. Raise the project to shadow (l) and I read \
                        the session before I suggest.";

/// Fixed replies the numbers fill on a card the session gave no options and the assistant no
/// answers, by the kind of stall: sent in the owner's name, so only once `enter` sends them.
fn ready_made(i: &AItem, open: Option<&Open>) -> Vec<String> {
    let none = Open::default();
    let o = open.unwrap_or(&none);
    let mut words: Vec<&str> = match i.stall.as_str() {
        "loose_ends" if !has_question(i) => {
            // A draft isn't ready to merge: none of these fit it.
            let ready: Vec<&PrInfo> = o.prs.iter().filter(|p| !is_draft(p)).collect();
            let mut w = Vec::new();
            if ready.iter().any(|p| p.checks_failed > 0) {
                w.extend([brief::FIX_CHECKS, "Close it"]);
            } else if !ready.is_empty() {
                // Once the checks have passed there is nothing to wait for.
                let passed = ready.iter().all(|p| p.checks_pending == 0);
                let merge = if passed {
                    "Merge it"
                } else {
                    "Merge it once the checks pass"
                };
                w.extend([merge, "Close it"]);
            }
            if o.running.is_some() {
                w.push(brief::STOP_LEFT_RUNNING);
                if ready.is_empty() {
                    w.push("What are you waiting for?");
                }
            }
            w
        }
        // The words name CI: only when that is what it waits on.
        "waiting" if waits_on_ci(open) => {
            let failed = o.prs.iter().any(|p| p.checks_failed > 0);
            if failed {
                vec![brief::FIX_CHECKS, "CI is done, carry on"]
            } else {
                vec!["CI is done, carry on"]
            }
        }
        "waiting" => vec!["Carry on"],
        "offer" => vec!["Yes, go ahead", "No, leave it"],
        "silent_end" => vec!["Carry on"],
        _ => Vec::new(),
    };
    words.dedup();
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// Whether a waiting session said it waits on CI or the checks.
fn waits_on_ci(open: Option<&Open>) -> bool {
    matches!(open.and_then(|o| o.waits_on), Some("CI" | "the checks"))
}

/// The level in one sentence, for the picker's second line.
fn level_sentence(l: Level) -> &'static str {
    match l {
        Level::Off => "off: I don't look at this project.",
        Level::Watch => "watch: I list what needs you. I don't judge it and I send nothing.",
        Level::Shadow => "shadow: I read each one and show what I'd say. Nothing is sent.",
        Level::Safe => "safe: I send low-risk replies myself and keep the rest for you.",
        Level::Autopilot => "autopilot: I send what your rules allow and keep the rest for you.",
    }
}

/// The care in one sentence, for the picker's second line.
fn care_sentence(c: Care) -> &'static str {
    match c {
        Care::Strict => {
            "strict: as normal, but only private steps you can undo, or ones a rule covers."
        }
        Care::Normal => "normal: I only answer from your rules or your own words, never a guess.",
        Care::Relaxed => {
            "relaxed: as normal, but rules also cover risky-sounding steps, never a merge."
        }
    }
}

/// `text` broken into lines of at most `width` characters at spaces (a longer word is cut);
/// each line break of `text` starts a new line.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let mut rest: Vec<char> = word.chars().collect();
            while rest.len() > width {
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                out.push(rest.drain(..width).collect());
            }
            let word: String = rest.into_iter().collect();
            let used = line.chars().count();
            if used == 0 {
                line = word;
            } else if used + 1 + word.chars().count() <= width {
                line.push(' ');
                line.push_str(&word);
            } else {
                out.push(std::mem::replace(&mut line, word));
            }
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

/// The part of a 409 that says why, when sending with `force` would get past it ("the session
/// has moved on", "couldn't check the session before sending"); `None` for any other refusal
/// (already resolved, another answer on its way), which `force` does not override.
pub fn force_reason(message: &str) -> Option<String> {
    if !message.contains("\"force\": true") {
        return None;
    }
    let why = message
        .split(": send with")
        .next()
        .unwrap_or(message)
        .trim();
    Some(why.to_owned())
}

/// The status line for a setting the server stored: `{name}: level …, care …`, the level as it
/// stands ("autopilot (capped at safe)", "default (watch)") when the server says what is in
/// effect.
pub fn setting_words(name: &str, v: &serde_json::Value) -> String {
    let word = |k: &str| v[k].as_str().map(str::to_owned);
    let level = match (word("level"), word("effective")) {
        (Some(l), Some(e)) if l != e => format!("{l} (capped at {e})"),
        (Some(l), _) => l,
        (None, Some(e)) => format!("default ({e})"),
        (None, None) => "default".to_owned(),
    };
    let care = word("care").unwrap_or_else(|| "default".to_owned());
    format!("{name}: level {level}, care {care}")
}

/// `HH:MM` on this machine's clock.
pub fn clock(ms: u64) -> String {
    let at = time::OffsetDateTime::from_unix_timestamp((ms / 1000) as i64)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let at = at.to_offset(crate::analytics::local_offset(at));
    format!("{:02}:{:02}", at.hour(), at.minute())
}

/// `as of 13:40`, with the day where that is not today.
pub fn as_of(ms: u64, now_ms: u64) -> String {
    let day = |ms: u64| {
        let at = time::OffsetDateTime::from_unix_timestamp((ms / 1000) as i64)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
        at.to_offset(crate::analytics::local_offset(at)).date()
    };
    let (then, today) = (day(ms), day(now_ms));
    let when = clock(ms);
    if then == today {
        format!("as of {when}")
    } else if Some(then) == today.previous_day() {
        format!("as of yesterday {when}")
    } else {
        let month = then.month().to_string();
        let month: String = month.chars().take(3).collect();
        format!("as of {} {month} {when}", then.day())
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What an item says it needs, in one line, as the lists show it.
pub fn item_text(i: &AItem) -> String {
    let (main, tail) = item_parts(i);
    format!("{main}{}", tail.unwrap_or_default())
}

/// [`item_text`] in two parts without the snapshot (`pooltime view assistant`): see
/// [`row_parts`].
fn item_parts(i: &AItem) -> (String, Option<String>) {
    // A guess of the judge's is no reply of the assistant's: named as one.
    let held = i.kind != "would_reply";
    if let Some(b) = i.brief.as_ref().filter(|b| held && b.is_guess()) {
        let guess = b.recommend_reply.as_deref().map(one_line);
        let tail = guess.map(|g| format!(" · my guess: \"{g}\""));
        return (row_parts(i, None, None).0, tail);
    }
    let would = match i.kind.as_str() {
        "would_reply" | "would_hold" => i.reply.as_deref(),
        _ => None,
    };
    let backed = i.brief.as_ref().and_then(|b| b.recommend_basis.as_deref());
    if let Some(r) = would.filter(|_| held && !crate::fleet::proto::ItemBrief::grounded(backed)) {
        // Filed by a server from before guesses, with nothing under it.
        let tail = format!(" · my guess: \"{}\"", one_line(r));
        return (row_parts(i, None, None).0, Some(tail));
    }
    row_parts(i, None, would)
}

/// A row's text in two parts: what is asked, was answered, or (for a loose end that asks
/// nothing) what the session left open, from `open`; then a grey tail a narrow row cuts first:
/// the reply the assistant would give (`say`: ` · I'd say "…"`), else for a loose end that asks
/// something its PR (` · #431 open`), for a waiting session its PR's checks.
fn row_parts(i: &AItem, open: Option<&Open>, say: Option<&str>) -> (String, Option<String>) {
    let said = |text: &Option<String>| text.as_deref().map(one_line).filter(|t| !t.is_empty());
    if SENT_KINDS.contains(&i.kind.as_str()) {
        return (answered_text(i), None);
    }
    let question = said(&i.question).map(|q| guess::plain(&q));
    let main = question.clone().unwrap_or_else(|| match i.stall.as_str() {
        "loose_ends" => left_open_text(open),
        // The target only when known: never a guess at CI.
        "waiting" => match open.and_then(|o| o.waits_on) {
            Some(on) => format!("Waiting on {on}, but nothing will wake it"),
            None => stall_label("waiting").to_owned(),
        },
        stall => stall_label(stall).to_owned(),
    });
    let would = say
        .map(one_line)
        .filter(|r| !r.is_empty())
        .map(|r| format!(" · I'd say \"{r}\""));
    let tail = would.or_else(|| {
        match i.stall.as_str() {
            "loose_ends" if question.is_some() => open.and_then(Open::short),
            "waiting" => open.and_then(Open::checks),
            _ => None,
        }
        .map(|t| {
            if t.starts_with(" · ") {
                t
            } else {
                format!(" · {t}")
            }
        })
    });
    (main, tail)
}

/// A sent item as "answered …", any other as what it asks.
fn answered_text(i: &AItem) -> String {
    let said = |text: &Option<String>| text.as_deref().map(one_line).filter(|t| !t.is_empty());
    let asked = || {
        let q = said(&i.question).map(|q| guess::plain(&q));
        q.unwrap_or_else(|| stall_label(&i.stall).into())
    };
    match i.kind.as_str() {
        "guessed" => match said(&i.reply) {
            Some(r) => format!("answered \"{r}\" (a guess)"),
            None => asked(),
        },
        "handled" => match said(&i.reply) {
            Some(r) => format!("answered \"{r}\""),
            None => asked(),
        },
        _ => asked(),
    }
}

/// A stall kind in words: the card's heading, and the row's text when the item has none.
fn stall_label(stall: &str) -> &'static str {
    match stall {
        "permission" => "Wants your OK to run something",
        "offer" => "Offered to do more",
        "loose_ends" => "Left open",
        "silent_end" => "Stopped partway",
        "waiting" => "Waiting, but nothing will wake it",
        "buried_ask" => "Asked you, then kept working",
        _ => "Asked you a question",
    }
}

/// The track record in one line: how shadow decisions matched, what was sent and kept, and the
/// level the figures argue for.
pub fn figures_text(p: &ProjectRow) -> String {
    let mut parts = vec![project_figures(p)];
    parts.extend(suggestion_text(p));
    parts.retain(|t| !t.is_empty());
    parts.join(" · ")
}

/// The level the figures argue for, as a question.
fn suggestion_text(p: &ProjectRow) -> Option<String> {
    match p.suggestion {
        Some(Suggest::Raise(to) | Suggest::Lower(to)) => Some(format!("move to {}?", to.as_str())),
        None => None,
    }
}

/// The figures alone, without the suggestion.
fn project_figures(p: &ProjectRow) -> String {
    let f = &p.figures;
    let mut parts = Vec::new();
    let shadow = f.shadow_matched + f.shadow_differed;
    if shadow > 0 {
        parts.push(format!("{} of {shadow} matched", f.shadow_matched));
        if f.shadow_differed > 0 {
            parts.push(format!("{} differed", f.shadow_differed));
        }
    }
    if f.sent > 0 {
        parts.push(format!("{} sent", f.sent));
        parts.push(format!("{} kept", f.kept));
        if f.unreviewed > 0 {
            parts.push(format!("{} unreviewed", f.unreviewed));
        }
    }
    if f.undone > 0 {
        parts.push(format!("{} undone", f.undone));
    }
    if f.wrong > 0 {
        parts.push(format!("{} wrong", f.wrong));
    }
    parts.join(" · ")
}

fn budget_text(b: &Budget) -> String {
    if b.state == "paused" {
        return "budget used up for now".into();
    }
    let allowed = format!("{:.0}%", b.allowance * 100.0);
    match b.used_share {
        Some(used) => format!("budget {:.0}% of {allowed} this week", used * 100.0),
        None => format!("budget {allowed} this week"),
    }
}

// ---- the app's side ----

impl App {
    /// The Assistant was removed (#482): never on, also when an older server still runs it and
    /// says so. Only the view's tests can switch it on, until its code goes too.
    pub fn assistant_on(&self) -> bool {
        #[cfg(not(test))]
        let old = false;
        #[cfg(test)]
        let old = self.old_assistant;
        old && self.snap.assistant.is_some()
            && self
                .snap
                .server_capabilities
                .iter()
                .any(|c| c == server_capability::ASSISTANT)
    }

    /// Whether an item (or anything of a session) shows under the profile filter: by its
    /// session when that is listed, else by its own profile.
    fn assistant_visible(&self, session_id: &str, profile: &str) -> bool {
        match self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == session_id)
        {
            Some(s) => self.profile.matches(&s.info),
            None => self.profile.id().is_none_or(|id| id == profile),
        }
    }

    fn assistant_items<'a>(&'a self, list: &'a [AItem]) -> impl Iterator<Item = &'a AItem> {
        list.iter()
            .filter(|i| self.assistant_visible(&i.session_id, &i.profile))
    }

    /// The handled items since [`State::since`] (the fetch reaches further back).
    fn assistant_handled(&self) -> impl Iterator<Item = &AItem> {
        let since = self.assistant.since;
        self.assistant
            .overview
            .iter()
            .flat_map(|ov| self.assistant_items(&ov.handled))
            .filter(move |i| i.created_at >= since)
    }

    fn assistant_projects(&self) -> impl Iterator<Item = &ProjectRow> {
        self.assistant
            .projects
            .iter()
            .filter(|p| self.profile.id().is_none_or(|id| id == p.profile))
    }

    /// Follow what changed: the page its decisions, the first screen the row under the cursor
    /// (if it is gone, the one now at its place).
    pub(super) fn assistant_fix(&mut self) {
        if self.assistant.page.is_some() {
            self.page_sync(Instant::now());
            return;
        }
        // The order is worked out once what is shown was fetched, then holds.
        let ready = self
            .assistant
            .fetched
            .as_ref()
            .is_some_and(|(_, p, with)| *with && p.as_deref() == self.profile.id());
        if self.assistant.home_stale && ready {
            self.assistant.home_stale = false;
            self.home_reorder();
        }
        let keys = self.home_rows();
        let st = &mut self.assistant;
        let found = st
            .sel
            .as_ref()
            .and_then(|s| keys.iter().position(|k| k == s));
        if found.is_none() && st.sel.is_some() {
            // The row the cursor was on is gone and it lands on another.
            st.guard_until = Some(Instant::now() + DISPLACED_FOR);
        }
        let at = found.unwrap_or_else(|| st.idx.min(keys.len().saturating_sub(1)));
        st.idx = at;
        st.sel = keys.get(at).cloned();
    }

    /// The first screen is entered (or shows another profile): its order is worked out afresh.
    pub(super) fn assistant_enter(&mut self) {
        self.assistant.home_stale = true;
        self.assistant.home_order.clear();
    }

    /// What to fetch for the card that was just opened, once: the item as the server has it now
    /// (a live question for one whose text isn't kept) and its session's latest activity.
    pub fn assistant_card_wanted(&mut self) -> Option<CardRequest> {
        self.assistant
            .card
            .as_ref()
            .filter(|c| !c.requested && (c.full || c.since.elapsed() >= REST))?;
        let item = self.assistant.card_item()?;
        let card = self.assistant.card.as_mut()?;
        card.requested = true;
        card.landed = false;
        card.asked_for = message_key(&item);
        card.loading = true;
        let machine = self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == item.session_id)
            .map(|s| s.machine.clone());
        Some(CardRequest {
            peek: !SENT_KINDS.contains(&item.kind.as_str()),
            id: item.id,
            session_id: item.session_id,
            profile: Some(item.profile).filter(|p| !p.is_empty()),
            machine,
        })
    }

    /// The card's own fetch landed; one for a card since closed or replaced is dropped.
    pub fn assistant_card_loaded(&mut self, f: CardFetched) {
        if let Some(card) = self.assistant.card.as_mut().filter(|c| c.id == f.id) {
            card.fetched = f.item.map(|mut i| {
                i.project = listed_as(i.project);
                i
            });
            card.recent = f.recent;
            card.landed = true;
            let whole = card.fetched.as_ref().and_then(|i| {
                let asked = i.asked.clone().filter(|a| !a.short)?;
                Some((i.fingerprint.clone(), asked))
            });
            if let Some(whole) = whole {
                self.assistant.whole.insert(f.id, whole);
                self.assistant.fill_asked();
                self.dialog_message_seen(f.id);
            } else {
                card.failed = true;
            }
            let here = self.assistant.card_item();
            let here = here.as_ref().and_then(message_key).is_none();
            if let Some(card) = self.assistant.card.as_mut().filter(|_| !here) {
                // One that is newer than the list has its message with the next.
                card.tries = card.tries.saturating_add(1);
                card.failed |= card.tries >= TRIES;
            }
            self.assistant.message_again(false);
        }
    }

    /// The tail of the open card's conversation landed (`None`: it couldn't be read, and the
    /// card shows the assistant's activity instead); one for a card since closed is dropped.
    pub fn assistant_card_transcript(&mut self, id: i64, said: Option<Vec<Said>>) {
        if let Some(card) = self.assistant.card.as_mut().filter(|c| c.id == id) {
            card.transcript = said;
            card.loading = false;
        }
    }

    /// The session's peek for the open card landed (`None`: it couldn't be read, and the card
    /// shows the item as the server has it); one for a card since closed or replaced is dropped.
    pub fn assistant_card_peek(&mut self, id: i64, peek: Option<Peek>) {
        // What a waiting session waits on, for its row too.
        let item = self.assistant.card_item().filter(|i| i.id == id);
        if let (Some(i), Some(p)) = (item.filter(|i| i.stall == "waiting"), peek.as_ref()) {
            if let Some((_, on)) = p
                .said
                .last()
                .or(p.last_text.as_ref())
                .and_then(|t| waiting_sentence(t))
            {
                self.assistant.waits_on.insert(i.id, on);
            }
        }
        if let Some(card) = self.assistant.card.as_mut().filter(|c| c.id == id) {
            card.peek = peek;
            // Lines came in above where it was scrolled to: back to the top.
            card.scroll = 0;
            card.moved = false;
        }
        self.reply_fit(Instant::now());
    }

    /// Scroll the card's body by `delta` lines, as far as it has lines past the screen.
    pub(super) fn card_scroll(&mut self, delta: isize) {
        let lines = self.assistant_card_lines(self.width as usize, self.page, self.wall_ms());
        let len = lines.len();
        // The screen's rows (`page` + 1); a card taller than that gives two of them to its
        // "more" markers.
        let rows = self.page + 1;
        let most = if len > rows {
            len.saturating_sub(rows.saturating_sub(2))
        } else {
            0
        };
        let was = self.assistant.card_at(&lines, rows).min(most);
        if let Some(card) = self.assistant.card.as_mut() {
            card.scroll = (was as isize + delta).clamp(0, most as isize) as usize;
            card.moved = true;
        }
    }

    /// A page of the card, up or `down`.
    fn card_page(&mut self, down: bool) {
        if let Some(to) = self.card_on(down) {
            self.card_to(to);
        }
    }

    /// The wheel, and the keys that move on the first screen.
    pub(super) fn assistant_step(&mut self, delta: isize) {
        if self.assistant.card_open() {
            // Under a card the wheel scrolls its body.
            self.card_scroll(delta);
            return;
        }
        if self.assistant.page.is_some() {
            self.page_wheel(delta);
            return;
        }
        let n = self.home_rows().len();
        let st = &mut self.assistant;
        st.idx = (st.idx as isize)
            .saturating_add(delta)
            .clamp(0, (n as isize - 1).max(0)) as usize;
        st.sel = None;
        st.guard_until = None;
        self.assistant_fix();
    }

    fn assistant_paused(&self) -> bool {
        self.snap.assistant.as_ref().is_some_and(|b| b.paused)
    }

    /// What the session of item `i` has open now, when it is in the snapshot.
    fn assistant_open_of(&self, i: &AItem) -> Option<Open> {
        let mut open = self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == i.session_id)
            .map(Open::of)?;
        if open.waits_on.is_none() {
            open.waits_on = self.assistant.waits_on.get(&i.id).copied();
        }
        Some(open)
    }

    /// The time now, in Unix milliseconds.
    pub(super) fn wall_ms(&self) -> u64 {
        #[cfg(test)]
        if let Some(t) = self.assistant.clock {
            return t;
        }
        crate::util::now_ms()
    }

    /// Item `i`'s session, while it is in the fleet.
    fn assistant_session_of(&self, i: &AItem) -> Option<&FleetSession> {
        self.snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == i.session_id)
    }

    /// Where what item `i` says links to ([`App::link_target`]): its paths are from the folder it was asked in, where that is known.
    /// Whether it is.
    fn item_target(&self, i: &AItem) -> (Option<super::links::Target>, bool) {
        let s = self.assistant_session_of(i);
        let target = s.and_then(|s| self.link_target(s));
        let asked = i.asked.as_ref().and_then(|a| a.folder.clone());
        match (target, asked.filter(|f| !f.is_empty())) {
            (Some(t), Some(cwd)) => (Some(super::links::Target { cwd, ..t }), true),
            (t, _) => (t, false),
        }
    }

    /// The brief of item `i`: on its card (`card`) with what the session's peek and transcript
    /// say, else (a row) from the item and the snapshot alone.
    fn assistant_brief_of(&self, i: &AItem, card: Option<&Card>, now_ms: u64) -> Brief {
        let what = if card.is_some() {
            "brief on its card"
        } else {
            "brief"
        };
        once::of_item(what, i, now_ms, || {
            let mut b = self.assistant_brief_alone(i, card, now_ms);
            self.look_lean(i, &mut b);
            self.lay_owed(i, &mut b);
            b
        })
    }

    /// The same as if its session owed nothing.
    fn assistant_brief_alone(&self, i: &AItem, card: Option<&Card>, now_ms: u64) -> Brief {
        let open = self.assistant_open_of(i);
        let peek = card.and_then(|c| item_peek(i, c.peek.as_ref()));
        let said = card.and_then(|c| card_said(c, i, peek));
        let waits = (i.stall == "waiting")
            .then(|| peek.and_then(|p| p.said.last().or(p.last_text.as_ref())))
            .flatten()
            .and_then(|t| waiting_sentence(t));
        let waits_on = waits
            .as_ref()
            .map(|w| w.1)
            .or(open.as_ref().and_then(|o| o.waits_on));
        let detail = self
            .assistant_session_of(i)
            .and_then(|s| s.info.detail.as_deref());
        let list = picks(i, peek, open.as_ref()).0;
        brief::brief(
            i,
            &BriefIn {
                picks: &list,
                open: open.as_ref(),
                peek,
                said: said.as_deref(),
                detail,
                waits: waits.as_ref(),
                waits_on,
                now_ms,
            },
        )
    }

    /// The open card's item and its brief.
    fn card_brief(&self) -> Option<(AItem, Brief)> {
        let card = self.assistant.card.as_ref()?;
        let i = self.assistant.card_item()?;
        let b = self.assistant_brief_of(&i, Some(card), self.wall_ms());
        Some((i, b))
    }

    /// Whether item `id` is listed under To check.
    fn assistant_to_check(&self, id: i64) -> bool {
        self.assistant
            .overview
            .as_ref()
            .is_some_and(|ov| ov.to_check.iter().any(|i| i.id == id))
    }

    /// The project row of `profile`/`project`, when listed.
    fn assistant_project(&self, profile: &str, project: &str) -> Option<&ProjectRow> {
        self.assistant
            .projects
            .iter()
            .find(|p| p.profile == profile && p.project == project)
    }

    /// The levels the server gave for a session (a newer server, while it is online).
    fn assistant_session_levels(&self, session_id: &str) -> Option<SessionLevels> {
        self.assistant
            .overview
            .as_ref()
            .and_then(|ov| ov.sessions.get(session_id).copied())
    }

    /// The level shown for a session: one just stored for it or its project, else the one the
    /// server gave for it, else the one the brief gives (sessions at shadow or above), else its
    /// project's, else what the item was made at.
    fn assistant_level_of(&self, i: &AItem) -> Level {
        let level = self
            .assistant_sent_level_of(i)
            .or_else(|| {
                self.assistant_session_levels(&i.session_id)
                    .map(|l| l.level)
            })
            .or_else(|| {
                self.snap
                    .assistant
                    .as_ref()
                    .and_then(|b| b.levels.get(&i.session_id).copied())
            })
            .or_else(|| {
                // With a level on its way, the one fetched: the item moves once it is stored.
                let scope = Scope::Project {
                    profile: i.profile.clone(),
                    project: i.project.clone(),
                };
                if self.assistant.level_out(&scope) {
                    self.assistant
                        .fetched_projects
                        .iter()
                        .find(|p| p.profile == i.profile && p.project == i.project)
                        .map(|p| p.level)
                } else {
                    self.assistant_project(&i.profile, &i.project)
                        .map(|p| p.level)
                }
            })
            .unwrap_or(i.level);
        // The server caps a session's level while paused; a project's it does not.
        if self.assistant_paused() {
            level.min(Level::Shadow)
        } else {
            level
        }
    }

    /// The level a session of item `i` runs at by what was sent and not yet fetched: its own,
    /// else (when it has none of its own) its project's, under the profile's cap.
    fn assistant_sent_level_of(&self, i: &AItem) -> Option<Level> {
        let own = self.assistant_session_levels(&i.session_id);
        let cap = |l: Level, max: Option<Level>| max.map_or(l, |max| l.min(max));
        if let Some(l) = self
            .assistant
            .stored_level(&Scope::Session(i.session_id.clone()))
        {
            return Some(cap(l, own.and_then(|o| o.max_level)));
        }
        if own.is_some_and(|o| o.stored.is_some()) {
            return None;
        }
        let project = Scope::Project {
            profile: i.profile.clone(),
            project: i.project.clone(),
        };
        let l = self.assistant.stored_level(&project)?;
        let max = self
            .assistant_project(&i.profile, &i.project)
            .and_then(|p| p.max_level)
            .or_else(|| own.and_then(|o| o.max_level));
        Some(cap(l, max))
    }

    /// The care of item `i`'s project: as sent and not yet fetched, else as fetched, else as
    /// the item was made at.
    fn assistant_care_of(&self, i: &AItem) -> Care {
        let project = Scope::Project {
            profile: i.profile.clone(),
            project: i.project.clone(),
        };
        let own = Scope::Session(i.session_id.clone());
        self.assistant
            .sent_care(&own)
            .or_else(|| self.assistant.sent_care(&project))
            .or_else(|| {
                self.assistant_session_levels(&i.session_id)
                    .and_then(|l| l.care)
            })
            .or_else(|| {
                self.assistant_project(&i.profile, &i.project)
                    .map(|p| p.care)
            })
            .unwrap_or(i.care)
    }

    /// What `l` steps a project from, and the cap it wraps at: its stored level (else the one
    /// in effect) and its profile's `max_level`, as the server last said them.
    fn assistant_project_base(
        &self,
        profile: &str,
        project: &str,
        fallback: Level,
    ) -> (Level, Level) {
        match self.assistant_project(profile, project) {
            Some(p) => (
                p.stored_level.unwrap_or(p.level),
                p.max_level.unwrap_or(Level::Autopilot),
            ),
            None => (fallback, Level::Autopilot),
        }
    }

    // -- fetching --

    /// What to fetch now, if anything: once the mode is first asked for, again whenever the
    /// brief's version or the profile filter changes, and (for the header's handled count) in
    /// the list modes too. One at a time; a failure waits. With the assistant off, nothing.
    pub fn assistant_wanted(&mut self, now: Instant) -> Option<Request> {
        if !self.assistant_on() {
            if self.assistant.fetched.is_some() || self.assistant.in_flight {
                self.assistant.reset();
            }
            return None;
        }
        let version = self.snap.assistant.as_ref()?.version;
        let profile = self.profile.id().map(str::to_owned);
        let projects = self.mode == ViewMode::Assistant;
        let st = &mut self.assistant;
        st.seen = true;
        if st.in_flight || st.retry_at.is_some_and(|t| now < t) {
            return None;
        }
        let stale = st.refetch
            || match &st.fetched {
                None => true,
                Some((v, p, with)) => *v != version || *p != profile || (projects && !with),
            };
        if !stale {
            return None;
        }
        st.in_flight = true;
        st.refetch = false;
        st.asked += 1;
        Some(Request {
            version,
            seq: st.asked,
            profile,
            projects,
            // Far enough back to know what was answered in the last 10 minutes ("answered 2m
            // ago"), whatever "handled since" counts from.
            since: st
                .since
                .min(crate::util::now_ms().saturating_sub(ANSWERED_FOR.as_millis() as u64)),
        })
    }

    /// The lists of `ov` as the server sends them, and what else it has of their items kept for
    /// [`App::served`].
    #[cfg(test)]
    fn serve(&mut self, ov: &mut Overview) {
        let Some(server) = self.server.as_mut() else {
            return;
        };
        for i in ov
            .items_mut()
            .filter(|i| i.asked.as_ref().is_some_and(|a| !a.short))
        {
            server.insert(i.id, i.clone());
            i.asked = i.asked.take().map(|a| Box::new(a.shortened()));
        }
    }

    /// The fetch of the item under the cursor, answered.
    #[cfg(test)]
    pub fn served(&mut self) {
        let short = |i: &AItem| i.asked.as_ref().is_some_and(|a| a.short);
        let id = self.assistant.card_item().filter(short).map(|i| i.id);
        let item = id.and_then(|id| self.server.as_ref()?.get(&id).cloned());
        let Some(item) = item else {
            return;
        };
        self.assistant_card_loaded(CardFetched {
            id: item.id,
            item: Some(item),
            recent: Vec::new(),
        });
    }

    pub fn assistant_loaded(&mut self, mut f: Fetched) {
        #[cfg(test)]
        self.serve(&mut f.overview);
        no_folders(&mut f.overview, f.projects.as_mut());
        for i in &mut f.overview.jobs {
            // What was answered is that it is not done.
            i.resolution = None;
        }
        let st = &mut self.assistant;
        st.in_flight = false;
        st.retry_at = None;
        // What the server stored before this fetch was asked, its projects show now (a fetch
        // for a list mode's header has none).
        if f.projects.is_some() {
            st.sent
                .retain(|s| s.shown_from.is_none_or(|from| f.seq < from));
        }
        st.fetched = Some((f.version, f.profile, f.projects.is_some()));
        st.overview = Some(f.overview);
        st.fill_asked();
        st.message_again(true);
        st.show_asks(f.seq);
        if let Some(projects) = f.projects {
            st.fetched_projects = projects;
        }
        // A fetch asked before the server stored a setting shows the old one: keep the new.
        st.show_sent();
        st.off.retain(|_, asked| f.seq <= *asked);
        self.assistant_answers_seen(f.seq);
        self.asks_fit();
        self.assistant_fix();
        self.reply_fit(Instant::now());
        #[cfg(test)]
        self.served();
    }

    /// The server stored the `level` and `care` sent for `scope`: the next fetch shows them,
    /// so one is asked for now, whether or not the brief's version reaches the view.
    pub fn assistant_setting_stored(
        &mut self,
        scope: &Scope,
        level: Option<Level>,
        care: Option<Care>,
    ) {
        let st = &mut self.assistant;
        let next = st.asked + 1;
        if let Some(s) = st.sent.iter_mut().find(|s| s.is_out(scope, level, care)) {
            s.shown_from = Some(next);
        }
        st.refetch = true;
    }

    /// The `level` and `care` sent for `scope` failed, so they were not stored: they show no
    /// longer (what else was sent for it still does) and a fetch is asked for, so the next
    /// `l`, `L` or `c` on `scope` starts from what the server has.
    pub fn assistant_setting_failed(
        &mut self,
        scope: &Scope,
        level: Option<Level>,
        care: Option<Care>,
    ) {
        let st = &mut self.assistant;
        if let Some(at) = st.sent.iter().position(|s| s.is_out(scope, level, care)) {
            st.sent.remove(at);
        }
        st.show_sent();
        st.refetch = true;
    }

    pub fn assistant_failed(&mut self, text: String, now: Instant) {
        let shown = self.mode == ViewMode::Assistant;
        let st = &mut self.assistant;
        st.in_flight = false;
        st.retry_at = Some(now + if shown { RETRY_SHOWN } else { RETRY_QUIET });
        // A stored setting still waits for a fetch to show it: ask again when the wait is over,
        // whether or not the brief's version moves meanwhile.
        if st.sent.iter().any(|s| s.shown_from.is_some()) {
            st.refetch = true;
        }
        if shown {
            self.set_status(text, true, now);
        }
    }

    /// The server said whether the owner now drives a session.
    pub fn assistant_driving(&mut self, session_id: &str, on: bool) {
        if on {
            self.assistant.driving.insert(session_id.to_owned());
        } else {
            self.assistant.driving.remove(session_id);
        }
    }

    // -- the list's additions --

    /// The clause at the end of the list header's counts: `· 3 need you · 7 handled since
    /// 23:40 · paused · ctrl+n`, each part only when there is something (the count and "paused"
    /// in amber); empty when the assistant is off, and in the Assistant mode, whose own header
    /// says it.
    pub fn assistant_clause(&self) -> Vec<Span<'static>> {
        if !self.assistant_on() || self.mode == ViewMode::Assistant {
            return Vec::new();
        }
        let grey = Style::new().fg(GREY);
        let amber = Style::new().fg(AMBER);
        let (needs, handled) = self.assistant_counts();
        let mut out = Vec::new();
        if needs > 0 {
            out.push(Span::styled(" · ", grey));
            out.push(Span::styled(need_you(needs), amber));
        }
        if handled > 0 {
            out.push(Span::styled(
                format!(" · {handled} handled since {}", clock(self.assistant.since)),
                grey,
            ));
        }
        if self.assistant_paused() {
            out.push(Span::styled(" · ", grey));
            out.push(Span::styled("paused", amber));
        }
        if needs > 0 {
            out.push(Span::styled(" · ctrl+n", grey));
        }
        out
    }

    /// (needing you, handled since), under the profile filter.
    fn assistant_counts(&self) -> (usize, usize) {
        let handled = self.assistant_handled().count();
        let needs = match (
            &self.assistant.overview,
            &self.profile,
            &self.snap.assistant,
        ) {
            (None, ProfileFilter::All, Some(b)) => b.needs_you as usize,
            (ov, ..) => (ov.iter())
                .flat_map(|ov| self.assistant_items(&ov.needs_you))
                .filter(|i| !self.assistant_leaves(i) && !self.ask_waits(i))
                .count(),
        };
        (needs, handled)
    }

    /// What the assistant puts in a session's detail text in the list, and whether it is in
    /// amber: "answering…" while it judges; "needs you: …" (amber) for a session with an item
    /// waiting on the owner that the list does not show under Needs input; "answered 2m ago ·
    /// {summary}" for ten minutes after it replied.
    pub fn assistant_note(&self, s: &FleetSession, now_ms: u64) -> Option<(String, bool)> {
        let brief = self
            .snap
            .assistant
            .as_ref()
            .filter(|_| self.assistant_on())?;
        let id = &s.info.session_id;
        if brief.judging.contains(id) {
            return Some(("answering…".into(), false));
        }
        let ov = self.assistant.overview.as_ref()?;
        if super::model::group_of(&s.info) != super::model::Group::NeedsInput {
            let mine = ov.needs_you.iter().find(|i| i.session_id == *id);
            if let Some(i) = mine.filter(|i| !self.assistant_leaves(i) && !self.ask_waits(i)) {
                let open = Open::of(s);
                return Some((
                    format!("needs you: {}", row_parts(i, Some(&open), None).0),
                    true,
                ));
            }
        }
        let window = ANSWERED_FOR.as_millis() as u64;
        ov.handled
            .iter()
            .filter(|i| i.session_id == *id && i.resolution.as_deref() != Some("undone"))
            .map(|i| i.created_at)
            .filter(|at| now_ms.saturating_sub(*at) < window)
            .max()
            .map(|at| {
                let when = format!("answered {} ago", age(now_ms, Some(at)));
                let said = super::model::summary(s);
                let text = if said.is_empty() {
                    when
                } else {
                    format!("{when} · {said}")
                };
                (text, false)
            })
    }

    /// The level shown at a list row's right edge: only for sessions at shadow or above.
    pub fn assistant_row_level(&self, s: &FleetSession) -> Option<Level> {
        if !self.assistant_on() {
            return None;
        }
        self.snap
            .assistant
            .as_ref()?
            .levels
            .get(&s.info.session_id)
            .copied()
    }

    // -- keys --

    /// Keys in the Assistant mode. Bare letters are commands here (there is no new-session
    /// prompt); the input line only takes text while an answer or a "wrong" note is written.
    pub(super) fn assistant_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        self.keys_were_for(now);
        let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
        let letter = match key.code {
            KeyCode::Char(c) if plain => Some(c),
            _ => None,
        };
        let asked = self.assistant.confirming();
        // Not where words are being written: each goes into those.
        let hush = self.assistant.hush.get().filter(|(t, _)| now < *t);
        let hush = hush.filter(|_| !asked && !self.assistant.writing());
        if let Some((until, why)) = hush {
            // What one types goes on: the rest of it is meant for the same.
            let types = letter.is_some() || matches!(key.code, KeyCode::Enter | KeyCode::Backspace);
            if types {
                let until = until.max(now + TYPING_GAP);
                self.assistant.hush.set(Some((until, why)));
                self.set_status(why, false, now);
                return Action::None;
            }
        }
        if let Some(c) = letter.filter(|_| !asked) {
            // The same key only. Each one ignored puts the end off, so while it is held it never gets
            // through.
            let held = key.kind == KeyEventKind::Repeat;
            let on = |(t, by): &(Instant, char)| *by == c && (held || now < *t);
            if let Some((until, _)) = self.assistant.spent.filter(on) {
                self.assistant.spent = Some((until.max(now + REPEAT_GAP), c));
                return Action::None;
            }
        }
        let moves = matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::PageUp
                | KeyCode::PageDown
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Esc
        );
        if moves || hush.is_none() {
            self.assistant.hush.set(None);
        }
        self.assistant.spent = None;
        let did = self.assistant_key_does(key, now);
        if asked && !self.assistant.confirming() {
            self.assistant.spent = letter.map(|c| (now + OWN_MOVE_FOR, c));
        }
        did
    }

    /// The terminal says that `key` was let go of: the next one is another press.
    pub(super) fn assistant_key_up(&mut self, key: KeyCode) {
        self.assistant
            .spent
            .take_if(|(_, by)| key == KeyCode::Char(*by));
    }

    /// Whether it counts whether a key is held or pressed anew.
    pub(super) fn assistant_asks_held(&self, now: Instant) -> bool {
        let spent = self.assistant.spent.is_some_and(|(t, _)| now < t);
        self.assistant.confirming() || spent
    }

    /// A paste is no key that was meant for something else: it ends what they wait for.
    pub(super) fn letters_go(&mut self) {
        self.assistant.hush.set(None);
        self.assistant.spent = None;
    }

    /// The owner did something: what a letter is now is their own doing.
    pub(super) fn assistant_letters(&self) {
        self.assistant.letters.set(self.letters());
    }

    /// What a letter is now, where that is no command.
    fn letters(&self) -> Option<Letters> {
        let st = &self.assistant;
        if let Some(c) = &st.confirm {
            return Some(Letters::Answer(c.id));
        }
        match st.field {
            Some(Field::Dialog(id) | Field::Say(id)) => Some(Letters::Text(id)),
            Some(_) => None,
            None => st.here().filter(|_| self.in_field()).map(Letters::Text),
        }
    }

    /// Something closed by itself while letters were for it: the next one is no command on what is
    /// there now.
    fn keys_were_for(&self, now: Instant) {
        let st = &self.assistant;
        let is = self.letters();
        let was = st.letters.replace(is);
        let Some(Letters::Text(id) | Letters::Answer(id)) = was.filter(|_| was != is) else {
            return;
        };
        let open = st.here() == Some(id) && self.dialog_here().is_some();
        let why = match open {
            true => "it changed: keys wait until you pause",
            false => "that question closed: keys wait until you pause",
        };
        st.hush.set(Some((now + DISPLACED_FOR, why)));
    }

    fn assistant_key_does(&mut self, key: KeyEvent, now: Instant) -> Action {
        // What the last setting or start did shows until the next key.
        self.assistant.said = None;
        self.reply_fit(now);
        let paused = self.assistant.enter_after.is_some_and(|(t, _)| now < t);
        let here = self.assistant.here().filter(|_| !paused);
        if let Some(r) = here.and_then(|id| self.assistant.replies.get_mut(&id)) {
            r.changed = false;
        }
        if key.code != KeyCode::Esc {
            self.assistant.leaving = false;
        }
        if key.code == KeyCode::Enter && key.modifiers.is_empty() && self.took_just_now(now) {
            return Action::None;
        }
        if let Some(c) = self.assistant.confirm.clone() {
            // Only `y` sends: an Enter meant for something else never does.
            let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
            return match key.code {
                KeyCode::Char('y' | 'Y') if plain => {
                    self.assistant_confirmed(c, now);
                    Action::None
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    // Leaving the mode drops the question.
                    self.switch_view();
                    Action::None
                }
                KeyCode::Char('n' | 'N') if !plain => Action::None,
                KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                    // Not sent: the answers are as they were.
                    self.assistant.confirm = None;
                    self.set_status(NOTHING_SENT, false, now);
                    Action::None
                }
                KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                    // Read all of it first.
                    let pages = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown);
                    let up = matches!(key.code, KeyCode::Up | KeyCode::PageUp);
                    self.asked_scroll(if up { -1 } else { 1 }, pages, now);
                    Action::None
                }
                _ => Action::None,
            };
        }
        if self.assistant.picker.is_some() {
            return self.picker_key(key);
        }
        if self.assistant.compose.is_some() {
            return self.compose_key(key, now);
        }
        if self.assistant.on_line() && !leaves_mode(key) {
            return self.line_key_press(key, now);
        }
        if self.assistant.card_open() {
            return self.card_key(key, now);
        }
        if self.assistant.page.is_some() {
            return self.page_key(key, now);
        }
        self.home_key(key, now)
    }

    /// `y`: the answers are held like any other.
    fn assistant_confirmed(&mut self, c: Confirm, now: Instant) {
        let item = self
            .assistant
            .listed(c.id)
            .filter(|i| i.resolution.is_none())
            .cloned();
        let Some(item) = item else {
            self.assistant.confirm = None;
            self.set_status("no longer open: nothing sent", true, now);
            return;
        };
        let dialog = self.dialog_fill(&item);
        let changed = dialog.as_ref().is_some_and(|f| f.changed);
        if !changed && !self.gate(now) {
            return;
        }
        self.assistant.confirm = None;
        if changed {
            self.dialog_look_again(&item, now);
            return;
        }
        let now_text = dialog.as_ref().map(dialog::Fill::text);
        if now_text.unwrap_or_else(|| self.assistant.reply_text()) != c.text {
            // `y` sends what stands above it, and nothing else. (A later stop of the session
            // called the question off: [`App::reply_fit`].)
            self.set_status("the answers changed: enter to send them", false, now);
            return;
        }
        if let Some(f) = dialog {
            self.dialog_hold(item, f, Some(&c), now);
            return;
        }
        self.page_hold(item, Some(&c), now);
    }

    /// Keys on the first screen.
    fn home_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if ctrl || alt {
            if ctrl && key.code == KeyCode::Char('s') {
                self.switch_view();
            }
            return Action::None;
        }
        if self.assistant.slash {
            match key.code {
                KeyCode::Enter
                | KeyCode::Esc
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Left
                | KeyCode::Right => self.assistant.slash = false,
                _ => return Action::None,
            }
            if key.code == KeyCode::Esc {
                return Action::None;
            }
        }
        match key.code {
            KeyCode::Char('/') => {
                self.help = false;
                self.assistant.slash = true;
            }
            KeyCode::Esc if self.help => self.help = false,
            // Back to the list mode it was opened from, as ctrl+n does.
            KeyCode::Esc => self.switch_view(),
            KeyCode::Char('?') => self.help = !self.help,
            KeyCode::Up => self.assistant_step(-1),
            KeyCode::Down => self.assistant_step(1),
            KeyCode::PageUp => self.assistant_step(-5),
            KeyCode::PageDown => self.assistant_step(5),
            KeyCode::Home => self.assistant_step(isize::MIN / 2),
            KeyCode::End => self.assistant_step(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l' | 'c' | 'x')
                if self.assistant_guarded(now) => {}
            KeyCode::Enter | KeyCode::Right => self.home_open(now),
            KeyCode::Char('p') if !shift => {
                self.assistant_enter();
                self.cycle_profile();
            }
            KeyCode::Char('P' | 'p') => {
                return Action::AssistantPause(!self.assistant_paused());
            }
            KeyCode::Char('l') => return self.assistant_level(false, now),
            KeyCode::Char('c') => return self.assistant_care(now),
            KeyCode::Char('x') => return self.home_dismiss(now),
            KeyCode::Tab | KeyCode::Char(' ' | '1'..='9') => {
                self.set_status("open a project to answer", false, now);
            }
            _ => {}
        }
        Action::None
    }

    /// `x` on a project: its level suggestion, until its figures change.
    fn home_dismiss(&mut self, now: Instant) -> Action {
        let row = match &self.assistant.sel {
            Some(Sel::Project(p, n)) => self.assistant_project(p, n),
            _ => None,
        };
        match row.filter(|r| r.suggestion.is_some()) {
            Some(r) => Action::AssistantDismissSuggestion {
                profile: r.profile.clone(),
                project: r.project.clone(),
            },
            None => {
                self.set_status("no suggestion to dismiss here", true, now);
                Action::None
            }
        }
    }

    /// ctrl+c in the mode: cancel the y/n, else clear a note, else the words at the marked
    /// question or all that is given here. False when there is none of that.
    pub(super) fn assistant_interrupt(&mut self, now: Instant) -> bool {
        let did = self.assistant_interrupts(now);
        self.assistant_letters();
        did
    }

    fn assistant_interrupts(&mut self, now: Instant) -> bool {
        self.reply_fit(now);
        let st = &mut self.assistant;
        if st.confirm.take().is_some() {
            self.set_status(NOTHING_SENT, false, now);
            return true;
        }
        if let Some(c) = st.compose.as_mut() {
            if c.text.is_empty() {
                st.compose = None;
                st.field = None;
            } else {
                c.text.clear();
            }
            return true;
        }
        self.line_clear() || self.dialog_clear() || self.reply_clear()
    }

    /// Keys while the owner's own words are typed under a question: every one is text.
    fn say_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if let Some(a) = self.newline_or_paste(key) {
            self.say_edited();
            return a;
        }
        if self.arrow_in_text(key) {
            self.part_in_sight();
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            // The words stay, as the answer.
            KeyCode::Esc => self.assistant.stop_writing(),
            KeyCode::Tab | KeyCode::Up | KeyCode::Down => {}
            KeyCode::Enter => return self.page_send(now),
            KeyCode::Char('y') if ctrl && self.say_yank() => self.say_edited(),
            KeyCode::PageUp | KeyCode::PageDown => {
                let by = if key.code == KeyCode::PageUp { -1 } else { 1 };
                self.asked_scroll(by, true, now);
            }
            _ => {
                let a = self.edit_key(key).unwrap_or(Action::None);
                self.say_edited();
                return a;
            }
        }
        Action::None
    }

    /// Keys on the item card, over its project's page. Letters are commands and any other is
    /// ignored; `space` (or `r`) writes under the marked question, a number ticks that answer.
    fn card_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('s') {
            self.switch_view();
            return Action::None;
        }
        if let Some(a) = self.dialog_key(key, now) {
            return a;
        }
        if self.assistant.writing() {
            return self.say_key(key, now);
        }
        match key.code {
            // An image where nothing is written yet starts that.
            KeyCode::Char('v') if ctrl => return Action::PasteImage,
            KeyCode::Esc if self.help => self.help = false,
            KeyCode::Esc if self.reply_esc(now) => {}
            KeyCode::Esc => self.card_close(),
            KeyCode::Backspace => self.part_back(),
            // Back to its decision on the page, as ← leaves a session in the session list.
            KeyCode::Left if key.modifiers.is_empty() => self.card_close(),
            KeyCode::Right if key.modifiers.is_empty() => {
                if let Some(i) = self.assistant.card_item() {
                    return self.open_session(&i.session_id, now);
                }
            }
            KeyCode::PageUp => self.card_page(false),
            KeyCode::PageDown => self.card_page(true),
            KeyCode::Up if key.modifiers.is_empty() => self.card_scroll(-1),
            KeyCode::Down if key.modifiers.is_empty() => self.card_scroll(1),
            KeyCode::Tab => return self.page_agree(now),
            KeyCode::Enter => return self.page_send(now),
            KeyCode::Char(' ') if !ctrl && !alt => self.card_start_writing(),
            KeyCode::Char('/') if !ctrl && !alt => self.line_open(now),
            KeyCode::Char('?') if !ctrl && !alt => self.help = !self.help,
            // What is held goes before a reply of the assistant's, as on the page.
            KeyCode::Char('u') if !ctrl && !alt && self.page_holding() => {
                return self.page_undo(now);
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                if let Some(a) = self.card_command(c, now) {
                    return a;
                }
                self.set_status("press space to write", false, now);
            }
            _ => {}
        }
        Action::None
    }

    /// Writing starts on the card (a paste does it too).
    pub(super) fn card_start_writing(&mut self) {
        if self.dialog_paste() {
            return;
        }
        self.say_open();
    }

    /// Agree with what the open decision recommends. A
    /// reply is ticked (nothing is sent: `enter` sends it, `esc` unticks it); taking it off the
    /// list, opening the session or keeping a sent reply happen at once, and leaving it goes on
    /// to the next item. Words the owner typed are never touched, and a `tab` right after the
    /// card opened is dropped.
    fn card_agree(&mut self, now: Instant) -> Action {
        let Some(card) = self.assistant.card.as_ref() else {
            return Action::None;
        };
        if card.opened.is_some_and(|t| now < t + AGREE_AFTER) {
            self.set_status("just opened: press again", false, now);
            return Action::None;
        }
        if self.card_brief().is_some_and(|(_, b)| b.offers()) {
            return self.tick_ask(now);
        }
        if let Some(a) = self.part_agree(now) {
            return a;
        }
        if self.assistant.answers().is_some() {
            return Action::None;
        }
        let Some((i, b)) = self.card_brief() else {
            return Action::None;
        };
        match b.rec {
            Rec::Say(text) => {
                if let Some(r) = self.reply_mut() {
                    r.pick(0, text);
                }
                self.note_asks();
                self.part_in_sight();
                Action::None
            }
            Rec::TakeOff => self.card_command('x', now).unwrap_or(Action::None),
            Rec::Open => self.open_session(&i.session_id, now),
            Rec::Keep => self.card_command('k', now).unwrap_or(Action::None),
            Rec::Leave(_) => {
                self.help = false;
                self.page_advance(Some(i.id), now);
                self.set_status("left as it is", false, now);
                Action::None
            }
            Rec::NoLean(_) | Rec::Parts | Rec::Ask(_) => {
                let picks = self.page_pick_keys().map(|p| format!("{p} pick · "));
                let picks = picks.unwrap_or_default();
                let text = format!("no suggestion here: {picks}space write");
                self.set_status(text, false, now);
                Action::None
            }
        }
    }

    /// A command key on the card while reading; `None` when `c` is no command here.
    fn card_command(&mut self, c: char, now: Instant) -> Option<Action> {
        let i = self.assistant.card_item()?;
        let open = self.assistant_open_of(&i);
        if let Some(d) = c.to_digit(10).filter(|d| (1..=9).contains(d)) {
            if self.part_marked().is_some() {
                return self.part_answer(d as usize - 1, c, now);
            }
            // A number ticks that answer; it isn't sent.
            let b = self.card_brief().map(|(_, b)| b);
            let (list, _) = self.assistant.card_picks(&i, open.as_ref(), b.as_ref());
            // Without Claude Code's mark: it is no part of the answer.
            let answer = guess::plain(list.get(d as usize - 1)?);
            let r = self.reply_mut()?;
            if r.typed(0).is_some() {
                let text = "it has your own words: space edits them, ctrl+c clears them";
                self.set_status(text, false, now);
                return Some(Action::None);
            }
            r.pick(0, answer);
            self.note_asks();
            self.part_in_sight();
            return Some(Action::None);
        }
        match c {
            'r' => {
                self.card_start_writing();
                Some(Action::None)
            }
            'o' => Some(self.open_session(&i.session_id, now)),
            't' => Some(self.drive_session(&i.session_id)),
            // The project's level, from the picker the first screen uses.
            'l' => Some(self.assistant_level(false, now)),
            'b' => Some(self.open_pr(&i, now)),
            'v' => Some(self.look(&i, now)),
            // Off the list: back to the page, on the next decision; `u` there brings it back.
            'x' if !SENT_KINDS.contains(&i.kind.as_str()) => {
                let fill = self.assistant.fills.get(&i.id);
                if fill.is_some_and(dialog::Fill::has_words) {
                    let text = "you have words here: ctrl+c clears them";
                    self.set_status(text, true, now);
                    return Some(Action::None);
                }
                if let Some(r) = self.assistant.reply() {
                    let key = if r.has_words() { "ctrl+c" } else { "esc" };
                    let text = format!("you have an answer here: {key} clears it");
                    self.set_status(text, true, now);
                    return Some(Action::None);
                }
                Some(self.page_off(i.id, now))
            }
            'u' if sent_and_open(&i) => Some(Action::AssistantUndo(i.id)),
            'k' if reviewable(&i) => Some(Action::AssistantConfirm(i.id)),
            'w' if reviewable(&i) => {
                self.assistant.compose = Some(Compose {
                    id: i.id,
                    text: Input::default(),
                });
                self.assistant.field = Some(Field::Note);
                self.part_in_sight();
                Some(Action::None)
            }
            _ => None,
        }
    }

    /// `b`: the item's pull request in the browser (the first open one), when it has one with a
    /// plain web link.
    fn open_pr(&mut self, i: &AItem, now: Instant) -> Action {
        // The one to look at first, where the brief names one.
        let look = self
            .card_brief()
            .filter(|(_, b)| b.look_first.is_some())
            .and_then(|(i, b)| self.page_pr(&i, &b))
            .map(|p| p.url);
        match look.or_else(|| self.assistant_open_of(i).and_then(|o| o.url())) {
            Some(url) => Action::OpenUrl(url),
            None => {
                self.set_status("no pull request to open here", true, now);
                Action::None
            }
        }
    }

    /// Whether keys that act at once are ignored now (see [`DISPLACED_FOR`]); says so when so.
    fn assistant_guarded(&mut self, now: Instant) -> bool {
        let guarded = self.assistant.guard_until.is_some_and(|t| now < t);
        if guarded {
            self.set_status("the list just changed: move or press again", false, now);
        }
        guarded
    }

    /// Keys while a "that was wrong" note is typed.
    fn compose_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if let Some(a) = self.newline_or_paste(key) {
            return a;
        }
        if self.arrow_in_text(key) {
            return Action::None;
        }
        match key.code {
            KeyCode::Esc => {
                self.assistant.compose = None;
                self.assistant.field = None;
                Action::None
            }
            KeyCode::Enter => {
                self.assistant.field = None;
                let Some(Compose { id, text }) = self.assistant.compose.take() else {
                    return Action::None;
                };
                self.assistant.pause(now, "the note went: press again");
                let text = text.text.trim().to_owned();
                Action::AssistantWrong {
                    id,
                    text: Some(text).filter(|t| !t.is_empty()),
                }
            }
            _ => self.edit_key(key).unwrap_or(Action::None),
        }
    }

    /// Attach to a session (the full-screen view), when it is online.
    fn open_session(&mut self, session_id: &str, now: Instant) -> Action {
        match self
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == session_id)
        {
            Some(s) => Action::Attach(s.clone()),
            None => {
                self.set_status("that session is not online", true, now);
                Action::None
            }
        }
    }

    /// Take a session over, or hand it back, as the server last said it stands.
    fn drive_session(&mut self, session_id: &str) -> Action {
        Action::AssistantDriving {
            session_id: session_id.to_owned(),
            on: !self.assistant.driving.contains(session_id),
        }
    }

    /// The project the keys are about: the open page's, or the one under the cursor.
    fn assistant_here(&self) -> Option<Key> {
        if let Some(p) = &self.assistant.page {
            return Some((p.profile.clone(), p.project.clone()));
        }
        match &self.assistant.sel {
            Some(Sel::Project(p, n)) => Some((p.clone(), n.clone())),
            _ => None,
        }
    }

    /// The session the keys are about, with what the footer calls it and its profile: the open
    /// decision's, or the one under the page's cursor.
    fn assistant_session_here(&self) -> Option<(String, String, String)> {
        if let Some(i) = self.assistant.card_item() {
            return Some((i.session_id.clone(), item_label(&i), i.profile));
        }
        let p = self.assistant.page.as_ref()?;
        let id = p.session_here()?;
        let s = (self.snap.sessions.iter()).find(|s| s.info.session_id == id)?;
        let name = s.info.name.clone();
        let label = if p.project.is_empty() {
            name
        } else {
            format!("{} · {name}", p.project)
        };
        Some((id.to_owned(), label, p.profile.clone()))
    }

    /// `l`: the level of the project under the cursor, or of the open page; `L`: the override
    /// of the open decision's own session, or of the session under the cursor. Opens the footer's picker on the stored level (the
    /// one in effect when none is stored, or the one just sent until a fetch says otherwise),
    /// with the values above the profile's cap shown but not pickable.
    fn assistant_level(&mut self, session: bool, now: Instant) -> Action {
        let item = self.assistant.card_item();
        let own = self.assistant_session_here().filter(|_| session);
        let (scope, label, profile, current, cap) = match (session, own, self.assistant_here()) {
            (true, Some(_), _) if self.assistant_paused() => {
                self.set_status(
                    "paused: levels are capped at shadow, so a session's level can't be set; resume first",
                    true,
                    now,
                );
                return Action::None;
            }
            (true, Some((id, label, profile)), _) => {
                let (base, cap) = match self.assistant_session_levels(&id) {
                    Some(l) => (
                        l.stored.unwrap_or(l.level),
                        l.max_level.unwrap_or(Level::Autopilot),
                    ),
                    None => {
                        let at = item.map_or(Level::Watch, |i| self.assistant_level_of(&i));
                        (at, Level::Autopilot)
                    }
                };
                (Scope::Session(id), label, profile, base, cap)
            }
            (false, _, Some((_, project))) if project.is_empty() => {
                self.set_status(
                    if self.assistant.page.is_some() {
                        "this session has no project: L sets its own level"
                    } else {
                        "no project: open it, and L sets the level of a session"
                    },
                    true,
                    now,
                );
                return Action::None;
            }
            (false, _, Some((profile, project))) => {
                let fallback = item.map_or(Level::Watch, |i| i.level);
                let (base, cap) = self.assistant_project_base(&profile, &project, fallback);
                (
                    Scope::Project {
                        profile: profile.clone(),
                        project: project.clone(),
                    },
                    project,
                    profile,
                    base,
                    cap,
                )
            }
            _ => {
                let what = if session {
                    "a decision or a session"
                } else {
                    "a project"
                };
                self.set_status(format!("pick {what} first"), true, now);
                return Action::None;
            }
        };
        if cap == Level::Off {
            // Not an error: the profile's owner chose it.
            let who = if profile.is_empty() {
                "This profile".to_owned()
            } else {
                self.profile_label(&profile)
            };
            self.set_status(
                format!("{who} is capped at off (max_level in the server's config)"),
                false,
                now,
            );
            return Action::None;
        }
        let current = self.assistant.sent_level(&scope).unwrap_or(current);
        let at = LEVELS.iter().position(|l| *l == current).unwrap_or(0);
        self.assistant.picker = Some(Picker {
            scope,
            label,
            cap: Some(cap),
            at,
            was: at,
        });
        Action::None
    }

    fn assistant_care(&mut self, now: Instant) -> Action {
        let item = || {
            let i = self.assistant.card_item();
            i.map_or(Care::Normal, |i| self.assistant_care_of(&i))
        };
        let (scope, label, current) = match self.assistant_here() {
            // With no project each session has its own.
            Some((_, project)) if project.is_empty() => {
                let Some((id, label, _)) = self.assistant_session_here() else {
                    let first = if self.assistant.page.is_some() {
                        "pick a decision or a session first"
                    } else {
                        "no project: open it, and c sets the care of a session"
                    };
                    self.set_status(first, true, now);
                    return Action::None;
                };
                let care = self.assistant_session_levels(&id).and_then(|l| l.care);
                (Scope::Session(id), label, care.unwrap_or_else(item))
            }
            Some((profile, project)) => {
                let row = self.assistant_project(&profile, &project);
                let care = row.map_or_else(item, |p| p.care);
                let label = project.clone();
                (Scope::Project { profile, project }, label, care)
            }
            None => {
                self.set_status("pick a project first", true, now);
                return Action::None;
            }
        };
        let current = self.assistant.sent_care(&scope).unwrap_or(current);
        let at = CARES.iter().position(|c| *c == current).unwrap_or(0);
        self.assistant.picker = Some(Picker {
            scope,
            label,
            cap: None,
            at,
            was: at,
        });
        Action::None
    }

    /// Keys while the footer's picker is open: ←/→ (or the key that opened it) choose,
    /// `enter` sets it, `esc` cancels.
    fn picker_key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(picker) = self.assistant.picker.as_mut() else {
            return Action::None;
        };
        match key.code {
            KeyCode::Char('s') if ctrl => {
                self.switch_view();
            }
            KeyCode::Left | KeyCode::Up => picker.step(-1),
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => picker.step(1),
            KeyCode::Char('l' | 'L') if picker.cap.is_some() => picker.step(1),
            KeyCode::Char('c') if picker.cap.is_none() => picker.step(1),
            KeyCode::Esc => self.assistant.picker = None,
            KeyCode::Enter => {
                let Some(picker) = self.assistant.picker.take() else {
                    return Action::None;
                };
                let sent = Sent {
                    scope: picker.scope.clone(),
                    label: picker.label.clone(),
                    level: None,
                    care: None,
                    was_level: None,
                    was_care: None,
                    was_effective: self.assistant_effective(&picker.scope),
                    shown_from: None,
                };
                if picker.cap.is_none() {
                    let care = CARES[picker.at];
                    self.assistant.send(Sent {
                        care: Some(care),
                        was_care: Some(CARES[picker.was]),
                        ..sent
                    });
                    return Action::AssistantSetting {
                        scope: picker.scope,
                        level: None,
                        care: Some(care),
                    };
                }
                if !picker.allowed(picker.at) {
                    // Opened on a level above the cap and left there: nothing to set.
                    return Action::None;
                }
                let level = LEVELS[picker.at];
                self.assistant.send(Sent {
                    level: Some(level),
                    was_level: Some(LEVELS[picker.was]),
                    ..sent
                });
                return Action::AssistantSetting {
                    scope: picker.scope,
                    level: Some(level),
                    care: None,
                };
            }
            _ => {}
        }
        Action::None
    }

    /// The level in effect for `scope` as last fetched: a project's, or a session's.
    fn assistant_effective(&self, scope: &Scope) -> Option<Level> {
        match scope {
            Scope::Project { profile, project } => self
                .assistant
                .fetched_projects
                .iter()
                .find(|p| p.profile == *profile && p.project == *project)
                .map(|p| p.level),
            Scope::Session(sid) => self.assistant_session_levels(sid).map(|l| l.level),
        }
    }

    /// The picker's second footer line: what the highlighted value does, and where it is now.
    pub fn assistant_picker_detail(&self) -> Option<Line<'static>> {
        let p = self.assistant.picker.as_ref()?;
        let (said, now) = match p.cap {
            Some(_) => (level_sentence(LEVELS[p.at]), LEVELS[p.was].as_str()),
            None => (care_sentence(CARES[p.at]), CARES[p.was].as_str()),
        };
        // How the project has done so far, where that is known.
        let figures = match &p.scope {
            Scope::Project { profile, project } if p.cap.is_some() => self
                .assistant_project(profile, project)
                .map(project_figures)
                .filter(|f| !f.is_empty())
                .map(|f| format!(" So far: {f}."))
                .unwrap_or_default(),
            _ => String::new(),
        };
        Some(Line::styled(
            format!("  {said} Now: {now}.{figures}"),
            Style::new().fg(GREY),
        ))
    }

    /// What the last setting did, until the next key in the mode.
    pub fn assistant_said(&self) -> Option<&str> {
        self.assistant.said.as_deref()
    }

    /// The server stored the `level` or `care` sent for `scope` (`answer`: the setting as
    /// stored and the level in effect): say what it did and what it covers of what is listed,
    /// in the footer until the next key while in the mode, else in the status line. A level
    /// raised to one that judges looks again at what was listed below it (the server does);
    /// anything else applies to what comes next.
    pub fn assistant_setting_said(
        &mut self,
        scope: &Scope,
        level: Option<Level>,
        care: Option<Care>,
        answer: &serde_json::Value,
        now: Instant,
    ) {
        let sent = self
            .assistant
            .sent
            .iter()
            .find(|s| s.is_out(scope, level, care))
            .cloned();
        let label = sent.as_ref().map_or_else(
            || match scope {
                Scope::Project { project, .. } => project.clone(),
                Scope::Session(_) => "the session".to_owned(),
            },
            |s| s.label.clone(),
        );
        let word = |k: &str| answer[k].as_str().map(str::to_owned);
        let mut text = if level.is_some() {
            let at = match (word("level"), word("effective")) {
                (Some(l), Some(e)) if l != e => format!("{l} (capped at {e})"),
                (Some(l), _) => l,
                (None, Some(e)) => format!("the default ({e})"),
                (None, None) => "the default".to_owned(),
            };
            let was = sent
                .as_ref()
                .and_then(|s| s.was_level)
                .filter(|w| Some(*w) != level);
            match was {
                Some(w) => format!("{label} is now at {at} (was {})", w.as_str()),
                None => format!("{label} is now at {at}"),
            }
        } else {
            let at = word("care").unwrap_or_else(|| "the default".to_owned());
            let was = sent
                .as_ref()
                .and_then(|s| s.was_care)
                .filter(|w| Some(*w) != care);
            match was {
                Some(w) => format!("{label} care is now {at} (was {})", w.as_str()),
                None => format!("{label} care is now {at}"),
            }
        };
        let listed: Vec<&AItem> = self
            .assistant
            .overview
            .iter()
            .flat_map(|ov| ov.needs_you.iter().chain(&ov.to_check))
            .filter(|i| !SENT_KINDS.contains(&i.kind.as_str()))
            .filter(|i| match scope {
                Scope::Project { profile, project } => {
                    i.profile == *profile && i.project == *project
                }
                Scope::Session(sid) => i.session_id == *sid,
            })
            .collect();
        // As the server compares them: the levels in effect, under the pause.
        let paused = self.assistant_paused();
        let cap = |l: Level| if paused { l.min(Level::Shadow) } else { l };
        let effective = serde_json::from_value::<Level>(answer["effective"].clone())
            .ok()
            .map(cap);
        let before = sent.as_ref().and_then(|s| s.was_effective).map(cap);
        // What the server looks at again (see its `look_again`): filed below the new level and
        // below one that sends, in a session that is online and, for a project, has no level
        // of its own.
        let online = |sid: &str| {
            self.snap
                .sessions
                .iter()
                .any(|s| s.info.session_id == sid && s.offline_since.is_none())
        };
        let own_level = |sid: &str| {
            matches!(scope, Scope::Project { .. })
                && self
                    .assistant_session_levels(sid)
                    .is_some_and(|l| l.stored.is_some())
        };
        let again = match (level, effective, before) {
            (Some(_), Some(e), Some(b)) if e > b && e.judges() => listed
                .iter()
                .filter(|i| i.level < e && !i.level.sends())
                .filter(|i| online(&i.session_id) && !own_level(&i.session_id))
                .count(),
            _ => 0,
        };
        let rest = match (again, listed.len()) {
            (1, _) => {
                "I'll look again at the one already listed, unless it is busy or yours.".to_owned()
            }
            (n, _) if n > 1 => {
                format!("I'll look again at the {n} already listed, unless one is busy or yours.")
            }
            (_, 0) => "It applies to what comes next.".to_owned(),
            (_, 1) => {
                "It applies to what comes next; the one already listed stays as it is.".to_owned()
            }
            (_, n) => {
                format!("It applies to what comes next; the {n} already listed stay as they are.")
            }
        };
        text.push_str(". ");
        text.push_str(&rest);
        if self.mode == ViewMode::Assistant {
            self.assistant.said = Some(text);
        } else {
            self.set_status(text, false, now);
        }
    }

    /// The footer while the level or care picker is open: the values, the one chosen in
    /// brackets, those above the cap dim.
    pub fn assistant_picker_line(&self) -> Option<Line<'static>> {
        let p = self.assistant.picker.as_ref()?;
        let grey = Style::new().fg(GREY);
        let (what, names): (&str, Vec<&str>) = match p.cap {
            Some(_) => ("level", LEVELS.iter().map(|l| l.as_str()).collect()),
            None => ("care", CARES.iter().map(|c| c.as_str()).collect()),
        };
        let mut spans = vec![Span::styled(format!("  {} {what}: ", p.label), grey)];
        for (n, name) in names.iter().enumerate() {
            if n > 0 {
                spans.push(Span::styled(" · ", grey));
            }
            if n == p.at {
                spans.push(Span::styled(
                    format!("[{name}]"),
                    Style::new().fg(LAVENDER).add_modifier(Modifier::BOLD),
                ));
            } else if p.allowed(n) {
                spans.push(Span::raw(name.to_string()));
            } else {
                spans.push(Span::styled(
                    format!("{name} (capped)"),
                    grey.add_modifier(Modifier::DIM),
                ));
            }
        }
        spans.push(Span::styled("  ←/→ choose · enter set · esc cancel", grey));
        Some(Line::from(spans))
    }

    // -- the screen --

    /// The first screen or the open page, in `width` by `height`.
    pub fn assistant_screen(
        &self,
        width: usize,
        height: usize,
        now_ms: u64,
        now: Instant,
    ) -> Drawn {
        let x = page::PAGE_WIDTH + 2;
        if self.assistant.page.is_none() {
            let wide = width >= page::SIDE_FROM;
            let left = if wide { page::PAGE_WIDTH } else { width };
            let mut d = self.assistant_home(left, height, wide, now_ms);
            if wide {
                let side = self.home_side(width - x, height, now_ms);
                d.side = side.map(|out| (x as u16, out));
            }
            return d;
        }
        let mut d = self.assistant_page(width, height, now_ms, now);
        if self.assistant.on_line() {
            // The keys are the line's: none of the page's does anything now.
            let spans = d.out.lines.iter_mut().flat_map(|l| l.spans.iter_mut());
            for s in spans.filter(|s| s.style.fg == Some(LAVENDER)) {
                s.style.fg = Some(GREY);
            }
        }
        if width >= page::SIDE_FROM {
            d.side = self
                .assistant_side(width - x, height)
                .map(|out| (x as u16, out));
        }
        d
    }

    /// Whether the cursor is on `sel`.
    pub fn assistant_at(&self, sel: Option<&Sel>) -> bool {
        match &self.assistant.page {
            Some(p) => p.cursor.as_ref() == sel,
            None => self.assistant.sel.as_ref() == sel,
        }
    }
    /// The footer in the mode: the question or writing in hand, else the keys of the card, the
    /// page or the first screen.
    pub fn assistant_footer_at(&self, width: usize, now: Instant) -> String {
        if self.assistant.confirming() {
            // The question is under its answers, with its keys: no other acts.
            return String::new();
        }
        if self.assistant.compose.is_some() {
            return "enter mark it wrong · esc drop it".into();
        }
        if !self.suggestions().is_empty() {
            return "tab/enter take it · ↑↓ pick · esc close the list".into();
        }
        if self.assistant.on_line() {
            return self.line_footer(width);
        }
        if self.assistant.writing() {
            return self.writing_footer(width);
        }
        if self.assistant.on_page() {
            return self.page_footer(width, now);
        }
        if self.assistant.card_open() {
            return self.card_footer(width, now);
        }
        if self.assistant.slash {
            let mut text = "/ starts new work on a project's page".to_owned();
            if let Some(Sel::Project(_, n)) = &self.assistant.sel {
                // Last, so on a narrow screen the name alone is shortened.
                text.push_str(&format!(" · enter opens {}", home::project_name(n)));
            }
            return text;
        }
        let wide = width >= home::WIDE;
        let mut keys = vec!["enter open", "↑↓ move"];
        // What has no project has no level or care of its own.
        if !matches!(&self.assistant.sel, Some(Sel::Project(_, n)) if n.is_empty()) {
            keys.push("l level");
            if wide {
                keys.push("c care");
            }
        }
        if let Some(Sel::Project(p, n)) = &self.assistant.sel {
            if self
                .assistant_project(p, n)
                .is_some_and(|r| r.suggestion.is_some())
            {
                keys.push(if wide {
                    "x dismiss the suggestion"
                } else {
                    "x dismiss"
                });
            }
        }
        if self.assistant_paused() {
            keys.push("P resume");
        } else if wide {
            keys.push("P pause");
        }
        keys.extend(["? keys", "esc sessions"]);
        keys.join(" · ")
    }

    #[cfg(test)]
    pub fn assistant_footer(&self, width: usize) -> String {
        self.assistant_footer_at(width, Instant::now())
    }

    /// [`App::assistant_footer_at`] with its keys in lavender, and in amber what `u` takes back.
    pub fn assistant_footer_line(&self, width: usize, now: Instant) -> Option<Line<'static>> {
        let grey = Style::new().fg(GREY);
        let text = truncate(
            &self.assistant_footer_at(width, now),
            width.saturating_sub(2),
        );
        let mut spans = vec![Span::raw("  ")];
        let mut held = false;
        for (n, part) in text.split(" · ").enumerate() {
            if n > 0 {
                spans.push(Span::styled(" · ", grey));
            }
            // How long is left goes on with it.
            if std::mem::take(&mut held) && part.trim_end_matches('s').parse::<u64>().is_ok() {
                spans.push(Span::styled(part.to_owned(), Style::new().fg(AMBER)));
                continue;
            }
            let (key, rest) = part.split_once(' ').unwrap_or((part, ""));
            spans.push(Span::styled(key.to_owned(), Style::new().fg(LAVENDER)));
            held = part.starts_with(page::TAKE);
            if !rest.is_empty() {
                let style = if held { Style::new().fg(AMBER) } else { grey };
                spans.push(Span::styled(format!(" {rest}"), style));
            }
        }
        Some(Line::from(spans))
    }

    /// The shortcuts the help grid shows: the first screen's, or the page's and card's.
    pub fn assistant_help_cells(&self) -> &'static [&'static str] {
        if self.assistant.page.is_some() {
            &PAGE_HELP
        } else {
            &HOME_HELP
        }
    }

    /// The item card's lines and the links on them. It leads with the brief: what is going on,
    /// what is open, what it needs of the owner and what the assistant would say or do (and
    /// why); then the other answers (the session's options, suggested or ready-made replies, and
    /// the keys that answer too); then, under `more`, what the session said, Recent and Notes.
    /// What is typed is at its question, never at the bottom.
    /// `rows`: how many of its lines the screen has room for, before it is scrolled.
    pub(super) fn assistant_card_lines(&self, width: usize, rows: usize, now_ms: u64) -> CardLines {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let cw = width.min(CARD_WIDTH);
        let room = cw.saturating_sub(2).max(1);
        let mut out = CardLines::default();
        let Some(card) = &self.assistant.card else {
            return out;
        };
        let Some(i) = self.assistant.card_item() else {
            let text = if self.assistant.overview.is_none() {
                " loading…"
            } else {
                " This item is no longer open: it was answered, dismissed or the session moved on. esc to go back."
            };
            out.extend(
                wrap(text.trim_start(), room)
                    .into_iter()
                    .map(|l| Line::styled(format!(" {l}"), grey)),
            );
            return out;
        };
        let open = self.assistant_open_of(&i);
        let none = Open::default();
        let o = open.as_ref().unwrap_or(&none);

        // Header: "project · session" on the left; the kind, level, care and how long on the
        // right.
        let care = self.assistant_care_of(&i);
        let how_long = age(now_ms, Some(i.created_at));
        let sent = SENT_KINDS.contains(&i.kind.as_str());
        let when = if sent {
            format!("answered {how_long} ago")
        } else if self.assistant_to_check(i.id) {
            format!("open {how_long}")
        } else {
            format!("waiting {how_long}")
        };
        let level_now = self.assistant_level_of(&i);
        let kind = brief::kind_word(&i, open.as_ref());
        let right = if sent {
            format!("{} · {} · {when}", level_now.as_str(), care.as_str())
        } else {
            format!(
                "{kind} · {} · {} · {when}",
                level_now.as_str(),
                care.as_str()
            )
        };
        let left = item_label(&i);
        let (lw, rw) = (left.chars().count(), right.chars().count());
        if 1 + lw + 2 + rw < cw {
            out.push(Line::from(vec![
                Span::styled(format!(" {left}"), bold),
                Span::raw(" ".repeat(cw - 1 - lw - rw - 1)),
                Span::styled(right, grey),
            ]));
        } else {
            out.push(Line::styled(format!(" {}", truncate(&left, room)), bold));
            out.push(Line::styled(format!(" {}", truncate(&right, room)), grey));
        }
        out.push(Line::styled(
            format!(" {}", "─".repeat(room)),
            Style::new().fg(DARK_GREY),
        ));

        let b = self.assistant_brief_of(&i, Some(card), now_ms);
        let peek = item_peek(&i, card.peek.as_ref());
        let said = card_said(card, &i, peek);
        let (target, asked_in) = self.item_target(&i);
        let linker = Linker {
            target: target.as_ref(),
            asked_in,
            prs: &o.prs,
            repo: crate::fleet::looks::repo_of(&i.project),
            looks: &i.looks,
            names: None,
            of: None,
        };
        let text_w = cw.saturating_sub(LABEL_W + 1).max(8);
        let label = |l: &str| Span::styled(format!(" {}", pad(l, LABEL_W - 1)), grey);

        // The decision, as its page has it open, with what the session said of each of its options.
        let several = matches!(b.rec, Rec::Parts);
        let mut right: Vec<Span<'static>> = risk_tag(&i)
            .map(|(t, red)| {
                let style = if red { Style::new().fg(RED) } else { grey };
                Span::styled(t, style)
            })
            .into_iter()
            .collect();
        if self.assistant.replies.get(&i.id).is_some_and(|r| r.changed) {
            right = vec![Span::styled(reply::CHANGED, Style::new().fg(AMBER))];
        }
        let title = self.assistant_title(&i, now_ms);
        let at = out.len();
        // As much of it as fits before it scrolls: what gives way is told of under `more`.
        let mut fit = Fit::ALL;
        let mut block = CardLines::default();
        let fill = self.dialog_fill(&i).or_else(|| self.dialog_past(&i));
        let ways: &[Fit] = match fill {
            Some(_) => &Fit::DIALOG,
            None => &Fit::CARD,
        };
        for f in ways.iter().copied() {
            fit = f;
            let frame = Frame {
                lead: Span::raw(" "),
                indent: 1,
                text: LABEL_W,
                edge: cw.saturating_sub(1),
                fit,
                full: true,
            };
            let right = right.clone();
            block = match &fill {
                Some(f) => self.dialog_block(&i, &title, &b, f, right, &frame, false),
                None => self.decision_block(&i, &title, &b, Some(card), right, &frame, now_ms),
            };
            if at + block.len() <= rows {
                break;
            }
        }
        out.keep = block.keep.map(|(from, end)| (from + at, end + at));
        out.head = block.head.map(|(from, end)| (from + at, end + at));
        out.asked = block.asked.map(|(from, end)| (from + at, end + at));
        (out.reads, out.head_ends) = (block.reads, block.head_ends);
        let pinned = std::mem::take(&mut block.pinned).into_iter();
        out.pinned = pinned.map(|(from, end)| (from + at, end + at)).collect();
        let must = std::mem::take(&mut block.must).into_iter();
        out.must = must.map(|(from, end)| (from + at, end + at)).collect();
        out.append(block);
        out.title = Some((at, title));
        // No further than to the end of it, which is in sight from its start where it fits.
        let past = out.len().saturating_sub(rows.saturating_sub(1));
        let fits = out.len() <= rows;
        if let Some((from, _)) = out.asked.filter(|_| card.to_ask) {
            out.start = Some(from);
        }
        out.start = out.start.filter(|_| !fits).map(|s| s.min(past));

        // What it has open: its PRs, and the work still running.
        let mut lead = Some(label(if o.prs.len() == 1 { "PR" } else { "PRs" }));
        if !o.prs.is_empty() || o.running.is_some() {
            out.push(Line::raw(""));
        }
        for p in &o.prs {
            out.push(pr_line(p, cw, lead.take().unwrap_or_else(|| label(""))));
        }
        if let Some(r) = &o.running {
            let quiet = now_ms.saturating_sub(i.created_at);
            let text = if quiet >= 3600 * 1000 && !sent {
                format!("{r}, {how_long} after its last word")
            } else {
                r.clone()
            };
            out.push(Line::from(vec![
                label("Running"),
                Span::raw(truncate(&text, text_w)),
            ]));
        }

        // The session's questions as it asked them, when its options aren't the numbered
        // answers (several questions, pick any, or the assistant's own answers).
        let questions = asked(peek);
        let source = self.assistant.card_picks(&i, open.as_ref(), Some(&b)).1;
        let from_options = source == Source::Options;
        if !questions.is_empty() && !from_options && !sent && !several && fill.is_none() {
            let several = questions.len() > 1;
            for (n, q) in questions.iter().enumerate() {
                out.push(Line::raw(""));
                if several {
                    let head = q
                        .header
                        .as_deref()
                        .map(str::trim)
                        .filter(|h| !h.is_empty())
                        .map_or_else(|| format!("Question {}", n + 1), guess::plain);
                    out.push(Line::styled(format!(" {head}"), bold));
                    out.wrapped(
                        vec![Span::raw(" ")],
                        vec![Span::raw(" ")],
                        &guess::plain(q.question.trim()),
                        linker,
                        room,
                        None,
                        Style::new(),
                    );
                }
                if q.multi_select {
                    out.push(Line::styled("   (pick any)", grey));
                }
                for opt in &q.options {
                    let label = one_line(&opt.label);
                    let style = if opt.recommended() {
                        Style::new().fg(GREEN)
                    } else {
                        Style::new()
                    };
                    for (k, l) in wrap(&label, room.saturating_sub(6).max(8))
                        .into_iter()
                        .enumerate()
                    {
                        let lead = if k == 0 { "   ·  " } else { "      " };
                        out.push(Line::from(vec![
                            Span::styled(lead, lavender),
                            Span::styled(l, style),
                        ]));
                    }
                    if let Some(d) = opt.description.as_deref().map(str::trim) {
                        for l in wrap(d, room.saturating_sub(6).max(8)) {
                            out.push(Line::styled(format!("      {l}"), grey));
                        }
                    }
                }
            }
        }

        // Under `more`: what the session said (unless the brief quoted all of it already),
        // Recent, and Notes.
        out.push(Line::raw(""));
        out.push(Line::styled(
            format!("{MORE_RULE}{}", "─".repeat(cw.saturating_sub(10))),
            Style::new().fg(DARK_GREY),
        ));
        // Right under the line, the first section needs no blank line above it.
        let more_at = out.len();
        // What had no room above.
        let facts = brief::told(&b).into_iter().skip(fit.facts);
        let why = brief::why_shown(&b, level_now).filter(|_| !fit.why && fill.is_none());
        let rest: Vec<(&str, String)> = facts.chain(why.map(|w| ("Why", w))).collect();
        if !rest.is_empty() {
            out.push(Line::styled(" More on this", bold));
            let mut before = "";
            for (l, text) in rest {
                let lead = vec![label(if l == before { "" } else { l })];
                let blank = vec![Span::raw(" ".repeat(LABEL_W))];
                out.wrapped(lead, blank, &text, linker, text_w, None, Style::new());
                before = l;
            }
        }
        let waits = (i.stall == "waiting" && !sent)
            .then(|| peek.and_then(|p| p.said.last().or(p.last_text.as_ref())))
            .flatten()
            .and_then(|t| waiting_sentence(t));
        let quoted = |t: &String| {
            waits.as_ref().is_some_and(|(q, _)| {
                let mut lines = CardLines::default();
                message_lines(&mut lines, t, room, Linker::default());
                one_line(t).contains(&one_line(q)) && lines.len() <= 2
            })
        };
        // All of it is above its dialog.
        let asked_text = i.asked.as_deref().map_or("", |a| a.text.trim());
        let above = fill.is_some() && !asked_text.is_empty();
        if let Some(text) = said.as_ref().filter(|t| !above && !quoted(t)) {
            if out.len() > more_at {
                out.push(Line::raw(""));
            }
            let head = if asked_whole(card, &i).is_some() {
                " It asked"
            } else {
                " The session said"
            };
            out.push(Line::styled(head, bold));
            if let Some(at) = card_said_at(card, &i) {
                out.right_align(vec![Span::styled(clock(at), grey)], cw.saturating_sub(1));
            }
            message_lines(&mut out, text, room, linker);
        }
        let gap = out.len() > more_at;
        // Those lines are from where it is now.
        let now = self.assistant_session_of(&i);
        let now = now.and_then(|s| self.link_target(s));
        let linker_now = Linker {
            target: now.as_ref(),
            asked_in: false,
            ..linker
        };
        self.card_recent(&mut out, card, &i, cw, linker_now, gap);

        // Each reason under its own label, a sentence to a line.
        let mut notes: Vec<(&str, String)> = Vec::new();
        let reason = Some(one_line(&i.reason)).filter(|r| !r.is_empty());
        if sent {
            if let Some(r) = &reason {
                notes.push(("Why", sentence(r)));
            }
        } else {
            notes.push(("Here", why_here(&i, open.as_ref()).to_owned()));
            // The judge's reason, unless the why-line said it already.
            let shown = b.why_is_reason;
            if let Some(r) = reason.filter(|r| r != "listed for you" && !shown) {
                // The level the item was filed at: a level raised since doesn't change why
                // this one came.
                if i.kind == "would_reply" {
                    notes.push(("Why", sentence(&r)));
                } else {
                    // Whose it is, is the label: then only the judge's own words, where it gave any.
                    let own = r
                        .strip_prefix("hard limit: ")
                        .and_then(|r| r.split_once(": "))
                        .map(|(_, own)| own.trim())
                        .filter(|own| i.always_ask && !own.is_empty());
                    let why = match own {
                        Some(own) => own.to_owned(),
                        None => plain_reason(&r, i.level).0,
                    };
                    notes.push(("Yours", sentence(&why)));
                }
            }
            let barred = b.owed.as_ref().filter(|o| o.stage == first::Stage::Barred);
            if let Some(o) = barred {
                notes.push(("Not asked", first::why_barred(o.why).to_owned()));
            }
            if let Some(rests) = brief::rests_on(&b, i.confidence.as_deref()) {
                notes.push(("How sure", rests));
            }
            if level_now == Level::Watch {
                notes.push(("Level", AT_WATCH.to_owned()));
            } else if i.level < level_now
                && !i.level.sends()
                && i.reply.is_none()
                && !(i.always_ask || i.stall == "permission")
            {
                // Listed before a raise: the look again replaces or updates it (not one the
                // assistant never answers).
                notes.push((
                    "Level",
                    format!(
                        "Listed at {}, before the level went up. I look again after a raise; a \
                         reply shows here if I have one.",
                        i.level.as_str()
                    ),
                ));
            }
        }
        if !notes.is_empty() {
            if out.len() > more_at {
                out.push(Line::raw(""));
            }
            out.push(Line::styled(" Notes", bold));
            for (name, text) in notes {
                let mut lead = name;
                for l in brief::sentences(&text)
                    .iter()
                    .flat_map(|s| wrap(&capitalized(s), text_w))
                {
                    out.push(Line::from(vec![label(lead), Span::styled(l, grey)]));
                    lead = "";
                }
            }
        }
        out
    }

    /// The card's Recent: the tail of the session's conversation (`you`, `session`, and
    /// `assistant` for what the assistant sent), the line the item is about marked in amber.
    /// Without a transcript, the assistant's own activity for the session, less this item's.
    fn card_recent(
        &self,
        out: &mut CardLines,
        card: &Card,
        i: &AItem,
        width: usize,
        linker: Linker,
        gap: bool,
    ) {
        let grey = Style::new().fg(GREY);
        let mut rows: Vec<(Option<u64>, Who, String, bool)> = Vec::new();
        let title;
        match card.transcript.as_deref().filter(|t| !t.is_empty()) {
            Some(said) => {
                title = "Recent";
                for l in said {
                    if let Some(m) = crate::fleet::ask::asked_for(&l.text) {
                        let text = format!("asked for {}", crate::fleet::ask::listed(&m));
                        rows.push((l.at, Who::Assistant, text, false));
                        continue;
                    }
                    let text = crate::fleet::claude::peek::redact(&l.text.replace("**", ""));
                    rows.push((l.at, l.who, one_line(&text), false));
                }
                // The line shown in full above is only marked here.
                if let Some(n) = ask_in(said, i) {
                    rows[n].3 = true;
                }
                let skip = rows.len().saturating_sub(CARD_RECENT);
                rows.drain(..skip);
            }
            None => {
                title = "Assistant activity";
                let acts: Vec<&Act> = card
                    .recent
                    .iter()
                    .filter(|a| a.item_id != Some(i.id))
                    .take(CARD_RECENT)
                    .collect();
                for a in acts.into_iter().rev() {
                    let who = if a.by_owner { Who::You } else { Who::Assistant };
                    rows.push((Some(a.at), who, one_line(&a.text), false));
                }
            }
        }
        if rows.is_empty() {
            return;
        }
        if gap {
            out.push(Line::raw(""));
        }
        out.push(Line::styled(
            format!(" {title}"),
            Style::new().add_modifier(Modifier::BOLD),
        ));
        for (at, who, text, ask) in rows {
            let at = at.map_or_else(|| " ".repeat(5), clock);
            // A narrow pane: who in three letters, and two lines each.
            let slim = width < SLIM;
            let lead = if slim {
                format!("{at} {} ", who.label().1)
            } else {
                format!(" {at}  {}  ", pad(who.label().0, 9))
            };
            let used = 1 + lead.chars().count();
            let most = if slim { 2 } else { 1 };
            let lines = rich::wrap(&linker.words(&text), width.saturating_sub(used), Some(most));
            for (n, pieces) in lines.into_iter().enumerate() {
                let first = vec![
                    // `▸` is a step.
                    Span::styled(if ask { "?" } else { " " }, Style::new().fg(AMBER)),
                    Span::styled(lead.clone(), grey),
                ];
                let next = vec![Span::raw(" ".repeat(used))];
                out.rich(if n == 0 { first } else { next }, pieces, Style::new());
            }
        }
    }
}

/// All of the message that asks, as the item's own fetch brought it (a newer server): also one the
/// session wrote more after.
fn asked_whole<'a>(card: &'a Card, i: &AItem) -> Option<&'a str> {
    let of = card
        .fetched
        .as_ref()
        .filter(|f| f.fingerprint == i.fingerprint)?;
    let asked = of.asked.as_deref().filter(|a| !a.short)?;
    Some(asked.text.as_str()).filter(|t| !t.trim().is_empty())
}

/// The session's message the card's item is about: its peek's latest text (when the peek is
/// the item's), else the transcript's line the item is about.
fn card_said(card: &Card, i: &AItem, peek: Option<&Peek>) -> Option<String> {
    let from_transcript = || {
        // The agent redacts transcript text as it does the peek's; masked again here in case an
        // older one didn't.
        card.transcript
            .as_deref()
            .and_then(|t| ask_in(t, i).map(|n| crate::fleet::claude::peek::redact(&t[n].text)))
    };
    if let Some(text) = asked_whole(card, i) {
        return Some(text.to_owned());
    }
    match peek {
        Some(p) => p.last_text.clone().or_else(from_transcript),
        None => from_transcript(),
    }
    .filter(|t| !t.trim().is_empty())
}

/// When the session said the card's line, from the transcript.
fn card_said_at(card: &Card, i: &AItem) -> Option<u64> {
    if asked_whole(card, i).is_some() {
        return card.fetched.as_ref()?.asked_at.or(i.asked_at);
    }
    let t = card.transcript.as_deref()?;
    t[ask_in(t, i)?].at
}

/// Which line of the card's transcript the item is about: the session's last line before the
/// item was made; for a reply the assistant sent, the session's last line before that reply.
fn ask_in(said: &[Said], i: &AItem) -> Option<usize> {
    let until = if SENT_KINDS.contains(&i.kind.as_str()) {
        let reply = i.reply.as_deref().map(one_line);
        said.iter()
            .rposition(|r| r.who == Who::Assistant && Some(one_line(&r.text)) == reply)
            .or_else(|| said.iter().rposition(|r| r.who == Who::Assistant))
    } else {
        None
    };
    match until {
        Some(n) => said[..n].iter().rposition(|r| r.who == Who::Session),
        None => said.iter().rposition(|r| {
            r.who == Who::Session && r.at.is_none_or(|at| at <= i.created_at + 1000)
        }),
    }
}

/// `text` with a closing full stop, unless it already ends a sentence.
fn sentence(text: &str) -> String {
    let t = text.trim_end();
    // A quote ends with its own.
    let inside = t.trim_end_matches(['"', '\'', '”', '’', ')']);
    if t.ends_with(['.', '!', '?', '…']) || inside.ends_with(['.', '!', '?', '…']) {
        t.to_owned()
    } else {
        format!("{t}.")
    }
}

/// The question text without what the server adds for its one-line form: a leading `answer: `
/// and, when the session's own `labels` are known, the trailing ` (a · b · c)` that lists
/// them. Anything else is left as it is.
fn strip_question(question: &str, labels: &[&str]) -> String {
    let mut q = question.trim();
    q = q.strip_prefix("answer: ").unwrap_or(q).trim_start();
    if let Some(first) = labels.first().filter(|f| !f.is_empty()) {
        let whole = format!(" ({})", labels.join(" · "));
        if let Some(rest) = q.strip_suffix(whole.as_str()) {
            q = rest;
        } else if q.ends_with(')') {
            // A summary the server cut or worded a little differently: it still opens on the
            // first option.
            if let Some(at) = q.rfind(&format!(" ({first}")) {
                q = &q[..at];
            }
        }
    }
    q.trim_end().to_owned()
}

/// An option's label as the card shows it: one line, without Claude Code's "(Recommended)"
/// mark (the card marks its pick itself).
fn option_label(label: &str) -> String {
    one_line(&guess::plain(label))
}

/// An answer as compared with an option label: one line, any case, without Claude Code's
/// "(Recommended)" mark.
fn answer_key(text: &str) -> String {
    one_line(&text.replace("(Recommended)", "")).to_lowercase()
}

/// Why an item is here, in plain words: the server's reasons name its internal rules
/// ("listed for you", "low confidence: …", "hard limit: money: …"). The flag says the words
/// stand alone (no "Why it came to you:" before them). An unknown reason is left as it is.
fn plain_reason(reason: &str, level: Level) -> (String, bool) {
    let reason = one_line(reason);
    if reason == "listed for you" {
        let text = if level == Level::Watch {
            AT_WATCH.to_owned()
        } else {
            format!("{} level: I only list this.", capitalized(level.as_str()))
        };
        return (text, true);
    }
    let rules: Vec<(&str, String)> =
        vec![
        (
            "level does not send replies",
            format!("at {} I don't send replies", level.as_str()),
        ),
        (
            "judge held it for the owner",
            "I think this one is yours to decide".into(),
        ),
        ("no reply to send", "I had no reply to suggest".into()),
        ("low confidence", "I wasn't sure enough to answer".into()),
        (
            "something is missing",
            "the session hasn't given you all you need to decide".into(),
        ),
        ("permission prompt", "permission prompts are always yours".into()),
        (
            "not a low-risk step at safe",
            "at safe I only send low-risk steps".into(),
        ),
        (
            "medium confidence at strict care",
            "at strict care I only answer when I'm sure".into(),
        ),
        (
            "not a private, reversible step or a rule at strict care",
            "at strict care I only answer private steps that can be undone, or ones a rule covers"
                .into(),
        ),
        (
            "medium confidence on a risky step at normal care",
            "I wasn't sure, and the step is risky".into(),
        ),
        (
            "medium confidence on an irreversible step at relaxed care",
            "I wasn't sure, and the step can't be undone".into(),
        ),
        ("hard limit: money", "spending money is always yours".into()),
        (
            "hard limit: destructive",
            "deleting data is always yours".into(),
        ),
        ("hard limit: going public", "going public is always yours".into()),
        (
            "hard limit: contacting people",
            "contacting people is always yours".into(),
        ),
        (
            "hard limit: physical step",
            "a physical step is always yours".into(),
        ),
        ("hard limit: secrets", "secrets are always yours".into()),
        (
            "hard limit: risky deploy",
            "a risky deploy is always yours".into(),
        ),
        (
            "hard limit: direction",
            "the direction of the work is always yours".into(),
        ),
    ];
    let rest_of = |prefix: &str| -> Option<String> {
        let rest = reason.strip_prefix(prefix)?;
        if rest.is_empty() {
            Some(String::new())
        } else {
            rest.strip_prefix(": ").map(str::to_owned)
        }
    };
    let join = |plain: &str, rest: &str| -> String {
        if rest.trim().is_empty() {
            sentence(&capitalized(plain))
        } else {
            format!(
                "{} {}",
                sentence(&capitalized(plain)),
                sentence(&capitalized(rest.trim()))
            )
        }
    };
    for (prefix, plain) in &rules {
        if let Some(rest) = rest_of(prefix) {
            return (join(plain, &rest), false);
        }
    }
    if let Some(rest) = rest_of("keyword screen") {
        // "keyword screen: deploy" or "keyword screen: deploy: <judge's reason>".
        let (word, rest) = rest.split_once(": ").unwrap_or((rest.as_str(), ""));
        let plain = format!("it mentions \"{word}\", which I always leave to you");
        return (join(&plain, rest), false);
    }
    if let Some(why) = rest_of("couldn't judge") {
        let plain = if why.is_empty() {
            "I couldn't judge it".to_owned()
        } else {
            format!("I couldn't judge it ({why})")
        };
        return (join(&plain, ""), false);
    }
    (reason, false)
}

fn capitalized(text: &str) -> String {
    let mut c = text.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The lines of `text`, each sentence of prose as one; a table's rule and a fence are none.
fn message_len(text: &str) -> usize {
    let mut code = false;
    let lines = text.lines().map(str::trim).map(|l| {
        if l.starts_with("```") {
            code = !code;
            return 0;
        }
        match code || list_mark(l) > 0 || l.starts_with('#') || table::cells(l).is_some() {
            true => usize::from(!l.is_empty() && (code || !table::is_rule(l))),
            false => crate::fleet::asking::sentences(l).len(),
        }
    });
    lines.sum()
}

/// A line of code in rows of `room`, as it is written.
fn code_rows(line: &str, room: usize) -> Vec<String> {
    let line = line.replace('\t', "    ");
    match line.width() <= room {
        true => vec![line],
        false => parts::wrap_words(&line, room),
    }
}

/// The session's message as card lines `room` wide, with light markdown: its marks dropped
/// ([`todo::plain`]), list items kept with their marks and wrapped under themselves, tables in
/// columns, code as it is without its fences, one blank line between paragraphs, and its links as
/// links.
fn message_lines(out: &mut CardLines, text: &str, room: usize, linker: Linker) {
    let start = out.len();
    let (mut blank, mut code) = (false, false);
    let all: Vec<&str> = text.lines().collect();
    let mut n = 0;
    while let Some(line) = all.get(n).map(|l| l.trim_end()) {
        n += 1;
        if line.trim_start().starts_with("```") {
            code = !code;
            continue;
        }
        if line.trim().is_empty() {
            blank = out.len() > start;
            continue;
        }
        if blank {
            out.push(Line::raw(""));
            blank = false;
        }
        let (rows, of) = match code {
            true => (Vec::new(), 0),
            false => table::rows(&all[n - 1..]),
        };
        if let Some(columns) = table::columns(&rows, room) {
            // Only one with a rule has a head.
            let head = of > 1 && table::is_rule(all[n]);
            for (k, row) in rows.iter().enumerate() {
                let (first, last) = table::lined(row, &columns);
                let style = match k == 0 && head {
                    true => Style::new().fg(GREY),
                    false => Style::new(),
                };
                let next = vec![Span::raw(" ".repeat(1 + first.width()))];
                let left = room.saturating_sub(first.width()).max(8);
                let first = vec![Span::raw(" "), Span::styled(first, style)];
                out.wrapped(first, next, &last, linker, left, None, style);
            }
            n += of - 1;
            continue;
        }
        if code {
            for l in code_rows(line, room) {
                out.push(Line::raw(format!(" {l}")));
            }
            continue;
        }
        let indent = line.chars().take_while(|c| *c == ' ').count().min(8);
        let body = line.trim_start();
        // The list mark, kept, and the room it takes for the lines under it.
        let mark = list_mark(body);
        let (head, rest) = body.split_at(mark);
        let rest = match table::cells(rest) {
            // One with no room for its columns.
            Some(_) if table::is_rule(rest) => continue,
            Some(row) => {
                let row: Vec<String> = row.iter().map(|c| todo::plain(c)).collect();
                row.join(" · ")
            }
            None => todo::plain(rest),
        };
        let hang = indent + head.chars().count();
        out.wrapped(
            vec![Span::raw(format!(" {}{head}", " ".repeat(indent)))],
            vec![Span::raw(format!(" {}", " ".repeat(hang)))],
            &rest,
            linker,
            room.saturating_sub(hang).max(8),
            None,
            Style::new(),
        );
    }
}

/// What marks an item the owner always decides, and whether it is red: every hard limit the
/// server names (from its reason) is red, in plain words ("deletes data"); a permission prompt,
/// or a kind the server doesn't name, is a neutral grey "always asked".
fn risk_tag(i: &AItem) -> Option<(String, bool)> {
    if !i.always_ask || SENT_KINDS.contains(&i.kind.as_str()) {
        return None;
    }
    let kind = i.reason.trim().strip_prefix("hard limit: ").unwrap_or("");
    // A job is the owner's to do: that says it already, and that it is done does nothing.
    let job = i.brief.as_deref().is_some_and(|b| b.job == Some(true));
    if job && (kind.is_empty() || kind.starts_with("physical step")) {
        return None;
    }
    let named = [
        ("destructive", "deletes data"),
        ("money", "spends money"),
        ("going public", "goes public"),
        ("contacting people", "contacts someone"),
        ("physical step", "physical step"),
        ("secrets", "secrets"),
        ("risky deploy", "risky deploy"),
        ("direction", "your call"),
    ]
    .into_iter()
    .find(|(k, _)| kind.starts_with(k));
    Some(match named {
        Some((_, word)) => (word.to_owned(), true),
        None => ("always asked".to_owned(), false),
    })
}

/// One of the session's PRs on the card, after `lead`: `#412  title`, its state and checks on
/// the right, in the session list's PR colours.
fn pr_line(p: &PrInfo, width: usize, lead: Span<'static>) -> Line<'static> {
    let tone = Style::new().fg(tone_color(super::model::pr_tone(p)));
    let number = format!("#{}", p.number);
    let mut right = pr_state(p).to_owned();
    if let Some(c) = checks_long(p) {
        right.push_str(" · ");
        right.push_str(&c);
    }
    let title = one_line(&p.title);
    // The right edge where the card's header ends.
    let end = width.saturating_sub(1);
    let lead_w = lead.width() + number.chars().count() + 2;
    let title = truncate(
        &title,
        end.saturating_sub(lead_w + right.chars().count() + 2),
    );
    let gap = end
        .saturating_sub(lead_w + title.chars().count() + right.chars().count())
        .max(2);
    Line::from(vec![
        lead,
        // Only its state has a colour.
        Span::styled(number, Style::new().fg(GREY)),
        Span::raw("  "),
        Span::raw(title),
        Span::raw(" ".repeat(gap)),
        Span::styled(right, tone),
    ])
}

/// "1 needs you", "3 need you".
pub fn need_you(n: usize) -> String {
    if n == 1 {
        "1 needs you".into()
    } else {
        format!("{n} need you")
    }
}

fn item_label(i: &AItem) -> String {
    if i.project.is_empty() {
        i.name.clone()
    } else {
        format!("{} · {}", i.project, i.name)
    }
}

/// The first screen's shortcuts.
const HOME_HELP: [&str; 12] = [
    "enter or → to open a project",
    "l to change its level",
    "c to change its care",
    "x to dismiss a level suggestion",
    "↑/↓ to move",
    "P to pause / resume all",
    "p to switch profiles",
    "click to open a project",
    "ctrl+n or esc to go back",
    "ctrl+s for the list modes",
    "",
    "? to close",
];

/// The shortcuts of a project's page and of a card.
const PAGE_HELP: [&str; 22] = [
    "tab to agree, 1-9 to pick",
    "enter to send, held 5s",
    "u to take back",
    "space to write your own",
    "→ the card, then the session",
    "← or esc to go back",
    "o to open the session",
    "v to open what it shows",
    "b to open the PR",
    "x off the list",
    "t to take over / hand back",
    "l to change the level",
    "L for this session's level",
    "c to change the care",
    "k / w: right or wrong",
    "↑/↓ to move",
    "pgup/pgdn to scroll",
    "ctrl+c to clear your words",
    "ctrl+n for the list",
    "/ to start new work here",
    "x to dismiss a to-do",
    "? to close",
];

// ---- `pooltime view assistant` ----

/// What sessions with no project are listed under.
const NO_PROJECT: &str = "No project";

/// The name `project` is listed by: none for a session's own folder, which is no project.
fn listed_as(project: String) -> String {
    if own_folder(&project) {
        String::new()
    } else {
        project
    }
}

/// List every session in a folder of its own under one name. The rows of the folders go: what is
/// set for one is its session's, and the server says it with the session.
fn no_folders(ov: &mut Overview, projects: Option<&mut Vec<ProjectRow>>) {
    for i in ov.items_mut() {
        i.project = listed_as(std::mem::take(&mut i.project));
    }
    if let Some(p) = projects {
        p.retain(|p| !own_folder(&p.project));
    }
}

/// The report `pooltime view assistant` prints: Needs you, with what the flags of the sessions in
/// `snap` ask for first, To check and Projects.
pub fn report(
    mut ov: Overview,
    mut projects: Vec<ProjectRow>,
    snap: &Snapshot,
    now_ms: u64,
) -> String {
    no_folders(&mut ov, None);
    // One line in each profile for those with no project, after the others.
    for p in &mut projects {
        p.project = listed_as(std::mem::take(&mut p.project));
    }
    let profiles: Vec<String> = projects.iter().map(|p| p.profile.clone()).collect();
    projects.sort_by_key(|p| {
        let at = profiles.iter().position(|q| *q == p.profile);
        (at, p.project.is_empty())
    });
    projects
        .dedup_by(|b, a| b.profile == a.profile && b.project.is_empty() && a.project.is_empty());
    let label = |i: &AItem| match i.project.as_str() {
        "" => format!("{NO_PROJECT} · {}", i.name),
        _ => item_label(i),
    };
    let mut out = String::new();
    if ov.paused {
        out.push_str("Paused: nothing is sent\n\n");
    }
    // A line's label, and what follows it.
    type Row = (String, String);
    let items = |out: &mut String, title: &str, rows: Vec<Row>, none: &str| {
        out.push_str(&format!("{title}\n"));
        if rows.is_empty() {
            out.push_str(&format!("  {none}\n"));
        }
        let w = rows.iter().map(|(l, _)| l.chars().count()).max();
        for (label, rest) in rows {
            out.push_str(&format!("  {}  {rest}\n", pad(&label, w.unwrap_or(0))));
        }
        out.push('\n');
    };
    let row = |i: &AItem| -> Row {
        let mut rest = format!(
            "{}  {}  {}",
            item_text(i),
            i.level.as_str(),
            age(now_ms, Some(i.created_at))
        );
        if let Some(line) = ask_words(i, now_ms) {
            rest.push_str(&format!("\n    {line}"));
        }
        (label(i), rest)
    };
    let todo = |s: &FleetSession| -> Option<Row> {
        let since = s.info.needs_you.as_ref()?.since;
        let project = listed_as(repo_project(&s.info.project));
        let working = if still_working(&s.info) {
            STILL_WORKING
        } else {
            ""
        };
        let what = home::todo_what(s);
        Some((
            format!("{} · {}", home::project_name(&project), s.info.name),
            format!("{what}{working}  to do  {}", age(now_ms, Some(since))),
        ))
    };
    let left = |i: &AItem| i.brief.as_ref().is_some_and(|b| b.leaves());
    let (leave, needs): (Vec<_>, Vec<_>) = ov.needs_you.drain(..).partition(left);
    let mut todos: Vec<&FleetSession> = snap.sessions.iter().collect();
    todos.retain(|s| home::listed_here(s));
    todos.sort_by(|a, b| home::todo_order(a, b));
    let needs = (todos.into_iter().filter_map(todo))
        .chain(needs.iter().map(row))
        .collect();
    items(&mut out, "Needs you", needs, "nothing needs you");
    if !leave.is_empty() {
        items(&mut out, "To leave", leave.iter().map(row).collect(), "");
    }
    let check = ov.to_check.iter().map(row).collect();
    items(&mut out, "To check", check, "nothing to check");
    if !ov.jobs.is_empty() {
        items(&mut out, "Your jobs", ov.jobs.iter().map(row).collect(), "");
    }
    if !ov.handled.is_empty() {
        out.push_str(&format!("Handled: {}\n\n", ov.handled.len()));
    }
    out.push_str("Projects\n");
    if projects.is_empty() {
        out.push_str("  none yet\n");
    }
    let several = projects
        .iter()
        .map(|p| p.profile.as_str())
        .collect::<HashSet<_>>()
        .len()
        > 1;
    let w = projects
        .iter()
        .map(|p| home::project_name(&p.project).chars().count())
        .max()
        .unwrap_or(0);
    let mut group: Option<&str> = None;
    for p in &projects {
        if several && group != Some(p.profile.as_str()) {
            group = Some(p.profile.as_str());
            out.push_str(&format!("  [{}]\n", p.profile));
        }
        if p.project.is_empty() {
            let name = pad(NO_PROJECT, w);
            out.push_str(&format!("  {name}  a level for each session\n"));
            continue;
        }
        let line = format!(
            "  {}  {}  {}  {}",
            pad(&p.project, w),
            pad(p.level.as_str(), LEVEL_WIDTH),
            pad(p.care.as_str(), CARE_WIDTH),
            figures_text(p)
        );
        out.push_str(line.trim_end());
        out.push('\n');
    }
    for b in &ov.budgets {
        out.push_str(&format!("\n{}: {}", b.profile, budget_text(b)));
    }
    if !ov.budgets.is_empty() {
        out.push('\n');
    }
    out
}

/// What the session owes the owner before item `i` is theirs to decide, as a line under it.
fn ask_words(i: &AItem, now_ms: u64) -> Option<String> {
    let ask = i.ask.as_deref().filter(|a| !a.missing.is_empty())?;
    let what = crate::fleet::ask::listed(&ask.missing);
    let ago = age(now_ms, ask.at);
    Some(match ask.state.as_str() {
        "offered" => format!(
            "I'd ask for {what} first: pooltime view assistant ask {}",
            i.id
        ),
        "waiting" => format!("asked the session for {what} {ago} ago"),
        "answered" => format!("the session answered: I had asked for {what}"),
        "unanswered" => format!("asked the session for {what} {ago} ago: no answer yet"),
        _ => format!("it still lacks {what}"),
    })
}

/// `GET /assistant/rules` and what a change of them answers.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct RulesAnswer {
    pub profile: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub rules: Vec<ARule>,
    #[serde(default)]
    pub retired: bool,
    #[serde(default)]
    pub changed: Option<ARule>,
    #[serde(default)]
    pub proposed: Vec<AProposal>,
}

/// A rule a session asked for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct AProposal {
    pub rule: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub always_ask: bool,
}

impl AProposal {
    /// Where it is for comes first: nothing in the words of a rule can pass for that.
    pub fn says(&self) -> String {
        let kind = if self.always_ask {
            "always ask"
        } else {
            "never ask"
        };
        let of = self.project.as_deref().unwrap_or("every project");
        format!("{kind}, {of}: {}", self.rule)
    }
}

/// Where a project's tracker is.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ATracker {
    pub project: String,
    pub prefix: String,
    pub address: String,
}

/// What `pooltime view assistant tracker` prints.
pub fn trackers_report(all: &[ATracker]) -> String {
    if all.is_empty() {
        return "no tracker has an address yet: pooltime view assistant tracker set OWNER/REPO ABC \
                https://linear.app/acme\n"
            .into();
    }
    let line = |t: &ATracker| format!("{}  {}  {}\n", t.project, t.prefix, t.address);
    all.iter().map(line).collect()
}

/// The proposed rule `arg` names: its number in the list (`p2`), or its words.
pub fn pick_proposal(
    arg: &str,
    project: Option<&str>,
    all: &[AProposal],
) -> Result<AProposal, String> {
    let here = |p: &&AProposal| project.is_none() || p.project.as_deref() == project;
    let n = arg.trim().strip_prefix(['p', 'P']);
    if let Some(n) = n.and_then(|n| n.parse::<usize>().ok()) {
        let found = n.checked_sub(1).and_then(|n| all.get(n));
        let found = found.filter(here).cloned();
        return found.ok_or_else(|| {
            format!("no proposed rule p{n}: `pooltime view assistant rules` numbers them")
        });
    }
    let mut found = all.iter().filter(here).filter(|p| p.rule == arg.trim());
    match (found.next(), found.next()) {
        (Some(p), None) => Ok(p.clone()),
        (Some(_), Some(_)) => Err("more than one proposed rule says that: name its project".into()),
        (None, _) => Err("no proposed rule says that, word for word".into()),
    }
}

/// One rule of the file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ARule {
    #[serde(default)]
    pub section: String,
    #[serde(default)]
    pub project: Option<String>,
    pub text: String,
    /// It may back an answer.
    #[serde(default)]
    pub standing: bool,
}

/// The rules `pooltime view assistant rules` prints, numbered as `remove` takes them.
pub fn rules_report(r: &RulesAnswer) -> String {
    let mut out = format!("Rules of profile {}\n", r.profile);
    if r.rules.is_empty() {
        out.push_str("\n  none yet: pooltime view assistant rules add \"…\"\n");
    }
    let w = r.rules.len().to_string().len();
    let mut under: Option<(&str, Option<&str>)> = None;
    for (n, rule) in r.rules.iter().enumerate() {
        let here = (rule.section.as_str(), rule.project.as_deref());
        if under != Some(here) {
            under = Some(here);
            let title = match here {
                ("", None) => "Rules",
                (s, None) => s,
                (_, Some(p)) => p,
            };
            out.push_str(&format!("\n{title}\n"));
        }
        let asks = rule.section.eq_ignore_ascii_case("always ask");
        let idle = if rule.standing || asks {
            ""
        } else {
            "  (backs no answer)"
        };
        out.push_str(&format!("  {:>w$}  {}{idle}\n", n + 1, rule.text));
    }
    if r.rules.iter().any(|r| r.standing) {
        out.push_str("\nOnly a rule that names the decision backs an answer.\n");
    } else {
        out.push_str("\nNone of these can back an answer: nothing is answered on a rule.\n");
    }
    if !r.proposed.is_empty() {
        out.push_str("\nProposed by sessions, followed only once you accept them\n");
        for (n, p) in r.proposed.iter().enumerate() {
            out.push_str(&format!("  p{}  {}\n", n + 1, p.says()));
        }
        out.push_str(
            "\nAt your own terminal: pooltime view assistant rules accept p1, or decline p1\n",
        );
    }
    if r.retired {
        out.push_str(
            "The file also says to take a session's own recommendation: I don't follow that.\n",
        );
    }
    if let Some(p) = &r.path {
        out.push_str(&format!("On the server: {p}\n"));
    }
    out
}

/// The rule `remove` names: its number in the list, or its words.
pub fn pick_rule(arg: &str, project: Option<&str>, rules: &[ARule]) -> Result<ARule, String> {
    if let Ok(n) = arg.trim().parse::<usize>() {
        return n
            .checked_sub(1)
            .and_then(|n| rules.get(n))
            .filter(|r| project.is_none() || r.project.as_deref() == project)
            .cloned()
            .ok_or_else(|| format!("no rule {n}: `pooltime view assistant rules` numbers them"));
    }
    Ok(ARule {
        section: String::new(),
        project: project.map(str::to_owned),
        text: arg.to_owned(),
        standing: false,
    })
}

/// What `level` names: a project (optionally in a profile) or a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Project {
        profile: Option<String>,
        project: String,
    },
    Session(String),
}

/// Decide whether `arg` names a project or a session: a name with a `/` (`owner/repo`) or one
/// of the projects the server lists is a project; otherwise it is tried as a session id against
/// `sessions`. A project's profile is `profile` when given, else the one profile that lists it
/// (none known: the server's default).
pub fn resolve_target(
    arg: &str,
    projects: &[ProjectRow],
    sessions: &Snapshot,
    profile: Option<&str>,
) -> Result<Target, String> {
    let known: Vec<&ProjectRow> = projects.iter().filter(|p| p.project == arg).collect();
    if arg.contains('/') || !known.is_empty() {
        let profile = match profile {
            Some(p) => Some(p.to_owned()),
            None => {
                let mut ids: Vec<&str> = known.iter().map(|p| p.profile.as_str()).collect();
                ids.sort();
                ids.dedup();
                match ids.as_slice() {
                    [] => None,
                    [one] => Some((*one).to_owned()),
                    many => {
                        return Err(format!(
                            "{arg} is in several profiles ({}): add --profile ID",
                            many.join(", ")
                        ))
                    }
                }
            }
        };
        return Ok(Target::Project {
            profile,
            project: arg.to_owned(),
        });
    }
    if sessions.sessions.iter().any(|s| s.info.session_id == arg) {
        return Ok(Target::Session(arg.to_owned()));
    }
    Err(format!(
        "no project or session called {arg:?} (a project is named like owner/repo; a session by its id)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionInfo, SessionState};
    use crate::fleet::server::assistant::budget::BudgetView;
    use crate::fleet::server::assistant::levels::Suggestion;
    use crate::fleet::server::assistant::store::{
        Figures as ServerFigures, Item, ItemKind, Outcome, Resolution,
    };
    use serde_json::json;

    fn server_item(kind: ItemKind) -> Item {
        Item {
            id: 7,
            profile: "default".into(),
            text_stored: true,
            session_id: "s1".into(),
            machine: "laptop".into(),
            project: "shop-app".into(),
            name: "checkout-v2".into(),
            level: Level::Safe,
            care: Care::Relaxed,
            kind,
            stall: crate::fleet::proto::StallKind::Question,
            question: Some("Deploy now?\n  Really?".into()),
            steps: vec!["one".into()],
            suggested_answers: vec!["yes".into()],
            reply: Some("yes".into()),
            reason: "because".into(),
            precedent: None,
            confidence: Some(crate::fleet::proto::Confidence::High),
            always_ask: false,
            decision_key: None,
            fingerprint: "f".into(),
            created_at: 5,
            resolved_at: Some(9),
            resolution: Some(Resolution::Undone),
            owner_text: None,
            outcome: Some(Outcome::Undone),
            safe_would_send: None,
            owner_always_ask: None,
            to_check: false,
            wrong_note: None,
            brief: None,
            judged_at: None,
            ask: None,
            looks: vec![],
            question_at: None,
            in_text: false,
            unread: None,
            place: None,
            asked: None,
            queued: false,
            answers: Vec::new(),
            hook: false,
            since: None,
            answered: None,
            later: None,
            looked_at: None,
            job_seen_at: None,
        }
    }

    #[test]
    fn the_servers_own_shapes_decode_into_the_views() {
        // A shape drifting on the server side breaks here, not on the owner's screen.
        let mut sent = server_item(ItemKind::WouldReply);
        sent.always_ask = true;
        let item: AItem = serde_json::from_value(serde_json::to_value(sent).unwrap()).unwrap();
        assert_eq!(item.id, 7);
        assert!(item.always_ask);
        assert_eq!(item.kind, "would_reply");
        assert_eq!(item.level, Level::Safe);
        assert_eq!(item.resolution.as_deref(), Some("undone"));
        assert_eq!(item_text(&item), "Deploy now? Really? · I'd say \"yes\"");
        let budget = BudgetView {
            summaries_today: 0,
            summary_cap: 60,
            profile: "default".into(),
            used_share: Some(0.04),
            allowance: 0.15,
            runs_today: 3,
            cap: 100,
            state: "ok".into(),
        };
        let b: Budget = serde_json::from_value(serde_json::to_value(&budget).unwrap()).unwrap();
        assert_eq!(budget_text(&b), "budget 4% of 15% this week");
        let figures: Figures = serde_json::from_value(
            serde_json::to_value(ServerFigures {
                sent: 4,
                kept: 3,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!((figures.sent, figures.kept), (4, 3));
        for (s, want) in [
            (Suggestion::Raise(Level::Safe), Suggest::Raise(Level::Safe)),
            (
                Suggestion::Lower(Level::Shadow),
                Suggest::Lower(Level::Shadow),
            ),
        ] {
            let got: Suggest = serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn an_item_without_text_says_what_kind_of_stall_it_was() {
        let mut item: AItem = serde_json::from_value(json!({
            "id": 1, "level": "watch", "care": "normal", "kind": "held",
            "stall": "permission", "question": null
        }))
        .unwrap();
        assert_eq!(item_text(&item), "Wants your OK to run something");
        // Without the snapshot (the printed report) a loose end can't say what is open.
        item.stall = "loose_ends".into();
        assert_eq!(item_text(&item), "Left something open");
        item.stall = "waiting".into();
        assert_eq!(item_text(&item), "Waiting, but nothing will wake it");
        item.stall = "nonsense".into();
        assert_eq!(item_text(&item), "Asked you a question");
        item.question = Some("  Which\nregion? ".into());
        assert_eq!(item_text(&item), "Which region?");
    }

    #[test]
    fn the_sessions_own_options_keep_their_numbers_when_it_is_left() {
        let mut item: AItem = serde_json::from_value(json!({
            "id": 1, "level": "shadow", "care": "normal", "kind": "would_hold",
            "stall": "question", "question": "Which glaze?"
        }))
        .unwrap();
        item.brief = Some(Box::new(crate::fleet::proto::ItemBrief {
            recommend_action: Some("wait".into()),
            ..Default::default()
        }));
        let b = brief::brief(&item, &brief::BriefIn::default());
        assert!(matches!(b.rec, Rec::Leave(_)));
        // Its prompt has the same ones: a missing one would shift them.
        let list = vec!["Wait".to_owned(), "Waiter's red".to_owned()];
        assert_eq!(with_rec(list.clone(), Source::Options, Some(&b)), list);
        let kept = with_rec(list, Source::Suggested, Some(&b));
        assert_eq!(kept, ["Waiter's red"]);
    }

    #[test]
    fn the_picker_steps_past_capped_levels_and_wraps() {
        let mut p = Picker {
            scope: Scope::Session("s".into()),
            label: "x".into(),
            cap: Some(Level::Safe),
            at: 2,
            was: 2,
        };
        let mut seen = vec![];
        for _ in 0..4 {
            p.step(1);
            seen.push(LEVELS[p.at]);
        }
        assert_eq!(seen, [Level::Safe, Level::Off, Level::Watch, Level::Shadow]);
        p.at = 0;
        p.step(-1);
        assert_eq!(LEVELS[p.at], Level::Safe, "left from off wraps to the cap");
        let mut care = Picker {
            cap: None,
            at: 2,
            ..p
        };
        care.step(1);
        assert_eq!(CARES[care.at], Care::Strict);
    }

    #[test]
    fn only_a_force_able_409_asks_for_confirmation() {
        let moved = "the session has moved on: send with \"force\": true to answer anyway";
        assert_eq!(
            force_reason(moved).as_deref(),
            Some("the session has moved on")
        );
        let unchecked = "couldn't check the session before sending: send with \"force\": true \
                         to answer anyway";
        assert_eq!(
            force_reason(unchecked).as_deref(),
            Some("couldn't check the session before sending")
        );
        assert_eq!(force_reason("that item is already resolved"), None);
        assert_eq!(force_reason("another answer is on its way"), None);
    }

    fn project(profile: &str, name: &str) -> ProjectRow {
        serde_json::from_value(json!({
            "profile": profile, "project": name, "level": "watch", "care": "normal"
        }))
        .unwrap()
    }

    fn snap_with(ids: &[&str]) -> Snapshot {
        Snapshot {
            sessions: ids
                .iter()
                .map(|id| FleetSession {
                    machine: "laptop".into(),
                    info: SessionInfo {
                        session_id: (*id).into(),
                        state: SessionState::Working,
                        ..Default::default()
                    },
                    offline_since: None,
                    placement: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_target_is_a_project_when_it_has_a_slash_or_is_known_else_a_session() {
        let projects = [
            project("claude-personal", "homelab"),
            project("claude-work", "homelab"),
        ];
        let snap = snap_with(&["abc123"]);
        // A slash: a project, whatever is known.
        assert_eq!(
            resolve_target("me/new-repo", &[], &snap, None),
            Ok(Target::Project {
                profile: None,
                project: "me/new-repo".into()
            })
        );
        // Known in one profile only: that profile.
        assert_eq!(
            resolve_target("homelab", &projects[..1], &snap, None),
            Ok(Target::Project {
                profile: Some("claude-personal".into()),
                project: "homelab".into()
            })
        );
        // Known in two: the owner has to say which; a profile flag settles it.
        let err = resolve_target("homelab", &projects, &snap, None).unwrap_err();
        assert!(
            err.contains("claude-personal, claude-work") && err.contains("--profile"),
            "{err}"
        );
        assert_eq!(
            resolve_target("homelab", &projects, &snap, Some("claude-work")),
            Ok(Target::Project {
                profile: Some("claude-work".into()),
                project: "homelab".into()
            })
        );
        // Not a project: a session id on the snapshot.
        assert_eq!(
            resolve_target("abc123", &projects, &snap, None),
            Ok(Target::Session("abc123".into()))
        );
        let err = resolve_target("nothing", &projects, &snap, None).unwrap_err();
        assert!(
            err.contains("no project or session called \"nothing\""),
            "{err}"
        );
    }

    #[test]
    fn the_report_lists_needs_you_to_check_and_projects() {
        let ov: Overview = serde_json::from_value(json!({
            "paused": true,
            "needs_you": [{"id": 1, "profile": "default", "session_id": "s1",
                "project": "shop-app", "name": "checkout-v2", "level": "shadow",
                "care": "strict", "kind": "held", "question": "Deploy now?",
                "created_at": 1_000_000},
                {"id": 4, "profile": "default", "session_id": "s4",
                "project": "shop-app", "name": "photos", "level": "shadow",
                "care": "strict", "kind": "held", "question": "Which photo?",
                "brief": {"needs": "Nothing, unless you want to.", "recommend_action": "wait"},
                "created_at": 1_000_000}],
            "to_check": [{"id": 2, "profile": "default", "session_id": "s2",
                "project": "shop-site", "name": "seo-fixes", "level": "shadow",
                "care": "strict", "kind": "would_reply", "reply": "fix it",
                "created_at": 1_000_000}],
            "handled": [{"id": 3, "level": "safe", "care": "normal", "kind": "handled"}],
            "budgets": [{"profile": "default", "used_share": 0.04, "allowance": 0.15,
                "state": "ok"}]
        }))
        .unwrap();
        let mut homelab = project("default", "homelab");
        homelab.level = Level::Safe;
        homelab.figures = Figures {
            sent: 11,
            kept: 11,
            ..Default::default()
        };
        homelab.suggestion = Some(Suggest::Raise(Level::Autopilot));
        let text = report(
            ov,
            vec![homelab],
            &Snapshot::default(),
            1_000_000 + 12 * 60_000,
        );
        let at = |s: &str| {
            text.find(s)
                .unwrap_or_else(|| panic!("{s:?} missing:\n{text}"))
        };
        assert!(at("Paused: nothing is sent") < at("Needs you"));
        assert!(at("Needs you") < at("To check") && at("To check") < at("Projects"));
        // What it would leave is no need of theirs.
        assert!(at("checkout-v2") < at("To leave") && at("To leave") < at("photos"));
        assert!(
            text.contains("shop-app · checkout-v2  Deploy now?  shadow  12m"),
            "{text}"
        );
        assert!(text.contains(" · I'd say \"fix it\""), "{text}");
        assert!(text.contains("Handled: 1"), "{text}");
        assert!(
            text.contains("homelab  safe       normal   11 sent · 11 kept · move to autopilot?"),
            "{text}"
        );
        assert!(
            text.contains("default: budget 4% of 15% this week"),
            "{text}"
        );
    }

    #[test]
    fn the_report_says_what_the_session_still_owes() {
        use crate::fleet::ask::Missing;
        use crate::fleet::server::assistant::store::{AskState, SessionAsk};
        let line = |state, at| {
            let mut i = server_item(ItemKind::Held);
            i.ask = Some(SessionAsk {
                missing: vec![Missing::Picture, Missing::Tested],
                state,
                at,
                why: None,
            });
            let i: AItem = serde_json::from_value(serde_json::to_value(i).unwrap()).unwrap();
            let ov = Overview {
                needs_you: vec![i],
                ..serde_json::from_value(json!({})).unwrap()
            };
            let text = report(ov, vec![], &Snapshot::default(), 4 * 60_000);
            let line = text.lines().find(|l| l.starts_with("    ")).unwrap();
            line.trim().to_owned()
        };
        assert_eq!(
            line(AskState::Offered, None),
            "I'd ask for a picture and proof of testing first: \
             pooltime view assistant ask 7"
        );
        assert_eq!(
            line(AskState::Waiting, Some(60_000)),
            "asked the session for a picture and proof of testing 3m ago"
        );
        assert!(line(AskState::Unanswered, Some(60_000)).ends_with("3m ago: no answer yet"));
        assert!(line(AskState::Answered, Some(60_000)).starts_with("the session answered"));
        assert_eq!(
            line(AskState::Barred, None),
            "it still lacks a picture and proof of testing"
        );
        // A state or a name of a newer server.
        let i: AItem = serde_json::from_value(json!({"id": 1, "level": "safe", "care": "normal",
            "kind": "held", "ask": {"missing": ["later"], "state": "later"}}))
        .unwrap();
        assert_eq!(ask_words(&i, 0), None);
    }

    #[test]
    fn the_rules_are_numbered_as_remove_takes_them() {
        let r: RulesAnswer = serde_json::from_value(json!({
            "profile": "default", "path": "/srv/rules/default.md", "retired": true,
            "rules": [
                {"section": "Never ask", "text": "Fix flaky tests.", "standing": true},
                {"section": "Never ask", "text": "Small things.", "standing": false},
                {"section": "Always ask", "text": "Money.", "standing": false},
                {"section": "Per project", "project": "o/shop", "text": "Paint it blue.",
                 "standing": true}]
        }))
        .unwrap();
        assert_eq!(
            rules_report(&r),
            "Rules of profile default\n\
             \nNever ask\n  1  Fix flaky tests.\n  2  Small things.  (backs no answer)\n\
             \nAlways ask\n  3  Money.\n\
             \no/shop\n  4  Paint it blue.\n\
             \nOnly a rule that names the decision backs an answer.\n\
             The file also says to take a session's own recommendation: I don't follow that.\n\
             On the server: /srv/rules/default.md\n"
        );
        assert_eq!(pick_rule("4", None, &r.rules).unwrap(), r.rules[3]);
        for no in ["0", "5"] {
            assert!(pick_rule(no, None, &r.rules).is_err(), "{no}");
        }
        assert!(pick_rule("1", Some("o/shop"), &r.rules).is_err());
        let said = pick_rule("Paint it blue.", Some("o/shop"), &r.rules).unwrap();
        assert_eq!(
            (said.text.as_str(), said.project.as_deref()),
            ("Paint it blue.", Some("o/shop"))
        );
    }

    #[test]
    fn what_sessions_propose_is_listed_apart_from_the_rules() {
        let r: RulesAnswer = serde_json::from_value(json!({
            "profile": "default", "rules": [],
            "proposed": [
                {"rule": "Paint it blue.", "project": "o/shop", "at": 1},
                {"rule": "Paint it blue.", "at": 2},
                {"rule": "A new font.", "always_ask": true, "at": 3}]
        }))
        .unwrap();
        let said = rules_report(&r);
        let want = "\nProposed by sessions, followed only once you accept them\n  \
                    p1  never ask, o/shop: Paint it blue.\n  \
                    p2  never ask, every project: Paint it blue.\n  \
                    p3  always ask, every project: A new font.\n";
        assert!(said.contains(want), "{said}");
        let pick = |arg: &str, of: Option<&str>| pick_proposal(arg, of, &r.proposed);
        assert_eq!(pick("p2", None).unwrap(), r.proposed[1]);
        assert_eq!(
            pick("Paint it blue.", Some("o/shop")).unwrap(),
            r.proposed[0]
        );
        assert_eq!(pick("A new font.", None).unwrap(), r.proposed[2]);
        for (no, of) in [
            ("p0", None),
            ("p4", None),
            ("1", None),
            ("Paint it blue.", None),
            ("p2", Some("o/shop")),
        ] {
            assert!(pick(no, of).is_err(), "{no}");
        }
    }

    #[test]
    fn the_report_lists_sessions_in_folders_of_their_own_together() {
        let folder = |n: u32| format!("~/pooltime-sessions/2026-03-0{n}-sort-the-lids-1a2b3c4{n}");
        let ov: Overview = serde_json::from_value(json!({
            "needs_you": [{"id": 1, "profile": "default", "session_id": "s1",
                "project": folder(1), "name": "sort-the-lids", "level": "shadow",
                "care": "strict", "kind": "held", "question": "Which shelf?",
                "created_at": 1_000_000}]
        }))
        .unwrap();
        let rows = vec![
            project("default", &folder(1)),
            project("default", &folder(2)),
            project("default", "homelab"),
            project("other", &folder(3)),
        ];
        let text = report(ov, rows, &Snapshot::default(), 1_000_000 + 12 * 60_000);
        assert!(!text.contains("pooltime-sessions"), "{text}");
        assert!(
            text.contains("No project · sort-the-lids  Which shelf?"),
            "{text}"
        );
        let list: Vec<&str> = text.split("Projects\n").nth(1).unwrap().lines().collect();
        assert_eq!(list[0].trim(), "[default]");
        assert!(list[1].starts_with("  homelab     "), "{text}");
        assert_eq!(list[2], "  No project  a level for each session");
        assert_eq!(list[3].trim(), "[other]");
        assert_eq!(list[4], "  No project  a level for each session");
        assert_eq!(list.len(), 5, "{text}");
    }

    #[test]
    fn the_question_loses_the_servers_prefix_and_options_summary() {
        let labels = [
            "Plan A (Recommended)",
            "Reliability only (PRs 1-2)",
            "Copy first",
        ];
        let q = "answer: The review found 3 gaps (2 small). Which plan should I follow? \
                 (Plan A (Recommended) · Reliability only (PRs 1-2) · Copy first)";
        assert_eq!(
            strip_question(q, &labels),
            "The review found 3 gaps (2 small). Which plan should I follow?"
        );
        // A summary cut short still goes, from where its first option starts.
        let cut = "answer: Which plan? (Plan A (Recommended) · Reliab…)";
        assert_eq!(strip_question(cut, &labels), "Which plan?");
        // The session's own text is left alone: no prefix, or parentheses that aren't options.
        assert_eq!(
            strip_question("Which plan (of 3)?", &labels),
            "Which plan (of 3)?"
        );
        assert_eq!(
            strip_question("Use the cache (v2)", &labels),
            "Use the cache (v2)"
        );
        // Without options only the prefix goes.
        assert_eq!(
            strip_question("answer: Ship it? (yes · no)", &[]),
            "Ship it? (yes · no)"
        );
    }

    #[test]
    fn internal_reasons_read_as_plain_words() {
        assert_eq!(
            plain_reason("listed for you", Level::Watch),
            (AT_WATCH.to_owned(), true)
        );
        let plain = |r: &str| plain_reason(r, Level::Safe).0;
        assert_eq!(
            plain("low confidence: the owner never said which region"),
            "I wasn't sure enough to answer. The owner never said which region."
        );
        assert_eq!(
            plain("hard limit: money: it buys a domain"),
            "Spending money is always yours. It buys a domain."
        );
        assert_eq!(
            plain("hard limit: destructive"),
            "Deleting data is always yours."
        );
        assert_eq!(
            plain("keyword screen: deploy: looks routine"),
            "It mentions \"deploy\", which I always leave to you. Looks routine."
        );
        assert_eq!(
            plain("couldn't judge: the judge timed out"),
            "I couldn't judge it (the judge timed out)."
        );
        assert_eq!(
            plain("judge held it for the owner: a product call"),
            "I think this one is yours to decide. A product call."
        );
        // What the view doesn't know stays as the server wrote it.
        assert_eq!(
            plain("deletes data (always asked)"),
            "deletes data (always asked)"
        );
        assert!(!plain_reason("low confidence", Level::Shadow).1);
    }

    #[test]
    fn the_message_keeps_its_paragraphs_and_lists_and_drops_bold() {
        let text = "**Short version:** two gaps.\n\n\n- first gap, which is long enough to wrap \
                    onto a second line\n2. second\n```\ncode\n```";
        let mut out = CardLines::default();
        message_lines(&mut out, text, 30, Linker::default());
        let lines: Vec<String> = out.lines.iter().map(|l| l.to_string()).collect();
        assert_eq!(
            lines,
            vec![
                " Short version: two gaps.",
                "",
                " - first gap, which is long",
                "   enough to wrap onto a second",
                "   line",
                " 2. second",
                " code",
            ],
            "{lines:#?}"
        );
    }
}
