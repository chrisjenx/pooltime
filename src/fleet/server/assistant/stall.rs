//! Stall detection: when a session is stuck waiting on the owner. Pure functions over fleet
//! state and a transcript peek, plus the grace gate that keeps the assistant from jumping in too
//! early. Everything is conservative: a missed cue only means no nudge.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use pooltime_plugin::{Peek, ToolStatus};
use sha2::{Digest, Sha256};

use crate::fleet::proto::{ActivityKind, FleetSession, SessionState, StallKind};
use crate::fleet::server::push::watch::needs_input;

/// `needs` that starts with one of these words is a tool permission prompt.
const PERMISSION_LEADS: &[&str] = &["approve", "allow", "permission"];
/// `needs` that contains one of these phrases is a tool permission prompt.
const PERMISSION_PHRASES: &[&str] = &["wants to run"];

/// A question addressed to the reader has one of these (whole words or phrases).
const READER_CUES: &[&str] = &[
    "you",
    "your",
    "you're",
    "should i",
    "do you want",
    "which",
    "can you",
    "confirm",
];
/// A sentence after a question that starts like this answers it.
const ANSWER_LEADS: &[&str] = &[
    "because",
    "since",
    "that's because",
    "it's because",
    "it is because",
    "this is because",
    "the answer",
    "answer:",
    "turns out",
];

/// A final question that starts like this is an offer to do more.
const OFFER_LEADS: &[&str] = &[
    "want me to",
    "should i",
    "shall i",
    "would you like",
    "do you want me to",
];
/// The last text says it is waiting on CI, checks or a merge queue.
const WAITING_CUES: &[&str] = &[
    "waiting on ci",
    "waiting for ci",
    "waiting on the ci",
    "waiting for the ci",
    "waiting on checks",
    "waiting for checks",
    "waiting on the checks",
    "waiting for the checks",
    "ci to pass",
    "ci to finish",
    "ci to complete",
    "checks to pass",
    "checks to finish",
    "checks to complete",
    "merge queue",
];
/// The last text lists work that is still to do.
const REMAINING_CUES: &[&str] = &["remaining", "still need", "left to do", "next i", "todo"];

/// A stall visible from fleet state alone, before any transcript is read.
pub fn suspect(s: &FleetSession) -> Option<StallKind> {
    if needs_input(s) {
        return Some(if is_permission(s.info.needs.as_deref()) {
            StallKind::Permission
        } else {
            StallKind::Question
        });
    }
    if s.info.state != SessionState::Done {
        return None;
    }
    let kind = s.info.activity.as_ref().map(|a| a.kind);
    if kind == Some(ActivityKind::Scheduled) {
        return None;
    }
    if has_open_pr(s) || kind == Some(ActivityKind::Background) {
        return Some(StallKind::LooseEnds);
    }
    None
}

/// `suspect`, refined with the transcript. Without a transcript this is `suspect` itself.
pub fn confirm(s: &FleetSession, peek: &Peek) -> Option<StallKind> {
    if !peek.transcript || needs_input(s) {
        return suspect(s);
    }
    match s.info.state {
        SessionState::Working => {
            if owner_questions(&peek.said).is_empty() {
                None
            } else {
                Some(StallKind::BuriedAsk)
            }
        }
        SessionState::Done => {
            if s.info.activity.as_ref().map(|a| a.kind) == Some(ActivityKind::Scheduled) {
                return None;
            }
            let last = last_text(peek);
            if last.is_some_and(ends_on_offer) {
                return Some(StallKind::Offer);
            }
            if last.is_some_and(|t| has_cue(t, WAITING_CUES)) {
                return Some(StallKind::Waiting);
            }
            let failed_last = peek
                .tools
                .last()
                .is_some_and(|t| t.status == ToolStatus::Error);
            if failed_last && last.is_some_and(|t| has_cue(t, REMAINING_CUES)) {
                return Some(StallKind::SilentEnd);
            }
            suspect(s)
        }
        _ => suspect(s),
    }
}

/// The question sentences in the session's own text that are addressed to the owner: each has a
/// cue for the reader and is not answered by the sentence right after it.
pub fn owner_questions(said: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for text in said {
        let sentences = sentences(text);
        for (i, sentence) in sentences.iter().enumerate() {
            if !is_question(sentence) || !has_cue(sentence, READER_CUES) {
                continue;
            }
            let answered = sentences
                .get(i + 1)
                .is_some_and(|next| starts_with_cue(next, ANSWER_LEADS));
            if !answered {
                found.push(sentence.to_string());
            }
        }
    }
    found
}

/// A hex digest of what makes this stall this stall: it changes when the session says more, asks
/// something else, or the owner types. Stored in the db and compared across restarts, so the
/// encoding is fixed: every field is length-prefixed and optional fields carry a presence byte.
pub fn fingerprint(s: &FleetSession, peek: &Peek) -> String {
    let mut h = Sha256::new();
    put_str(&mut h, &s.info.session_id);
    match &s.info.needs {
        Some(needs) => {
            h.update([1]);
            put_str(&mut h, needs);
        }
        None => h.update([0]),
    }
    h.update((peek.said.len() as u64).to_le_bytes());
    for said in &peek.said {
        put_str(&mut h, said);
    }
    match peek.last_user_at {
        Some(at) => {
            h.update([1]);
            h.update(at.to_le_bytes());
        }
        None => h.update([0]),
    }
    hex::encode(h.finalize())
}

fn put_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

/// Holds the assistant back until a stall has lasted the grace period, and until the owner has
/// been quiet.
pub struct Gate {
    grace: Duration,
    quiet: Duration,
    /// session id -> (stall key, when this key was first seen).
    seen: HashMap<String, (String, Instant)>,
}

impl Gate {
    pub fn new(grace: Duration, quiet: Duration) -> Gate {
        Gate {
            grace,
            quiet,
            seen: HashMap::new(),
        }
    }

    /// Records the first time this (session, key) is seen; true once it has stood for the grace
    /// period. A different key for the same session starts the clock again.
    pub fn ripe(&mut self, session_id: &str, key: &str, now: Instant) -> bool {
        let first = match self.seen.get_mut(session_id) {
            Some((seen_key, first)) if seen_key == key => *first,
            Some(entry) => {
                *entry = (key.to_string(), now);
                now
            }
            None => {
                self.seen
                    .insert(session_id.to_string(), (key.to_string(), now));
                now
            }
        };
        now.saturating_duration_since(first) >= self.grace
    }

    /// Drops a session's clock, for when its stall clears or the session vanishes.
    pub fn forget(&mut self, session_id: &str) {
        self.seen.remove(session_id);
    }

    /// The owner has not typed (`last_user_at_ms`) or looked at the session
    /// (`owner_replied_at_ms`) for the quiet period. The later of the two counts.
    pub fn owner_quiet(
        &self,
        last_user_at_ms: Option<u64>,
        owner_replied_at_ms: Option<u64>,
        now_ms: u64,
    ) -> bool {
        match last_user_at_ms.max(owner_replied_at_ms) {
            None => true,
            Some(latest) => u128::from(now_ms.saturating_sub(latest)) >= self.quiet.as_millis(),
        }
    }
}

fn is_permission(needs: Option<&str>) -> bool {
    let Some(needs) = needs else { return false };
    let lower = needs.trim().to_lowercase();
    let first = lower
        .split(|c: char| !c.is_alphabetic())
        .next()
        .unwrap_or_default();
    PERMISSION_LEADS.contains(&first) || has_cue(&lower, PERMISSION_PHRASES)
}

/// A PR badge or entry that is open or a draft.
fn has_open_pr(s: &FleetSession) -> bool {
    let open = |state: &str| state.eq_ignore_ascii_case("open");
    s.info.pr.as_ref().is_some_and(|p| open(&p.state))
        || s.info
            .prs
            .iter()
            .any(|p| open(&p.state) || p.state.eq_ignore_ascii_case("draft"))
}

/// The session's latest words: the last of `said`, else `last_text`.
fn last_text(peek: &Peek) -> Option<&str> {
    peek.said
        .last()
        .map(String::as_str)
        .or(peek.last_text.as_deref())
}

fn ends_on_offer(text: &str) -> bool {
    sentences(text)
        .last()
        .is_some_and(|last| is_question(last) && starts_with_cue(last, OFFER_LEADS))
}

/// Sentences of `text`, each trimmed. A sentence ends at `.`, `!` or `?` followed by whitespace
/// or the end, and at a line break.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut start = 0;
        let mut chars = line.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            let end_mark = matches!(c, '.' | '!' | '?');
            let boundary = end_mark && chars.peek().is_none_or(|(_, next)| next.is_whitespace());
            if boundary {
                let end = i + c.len_utf8();
                push_sentence(&mut out, &line[start..end]);
                start = end;
            }
        }
        push_sentence(&mut out, &line[start..]);
    }
    out
}

fn push_sentence<'a>(out: &mut Vec<&'a str>, s: &'a str) {
    let s = s.trim();
    if !s.is_empty() {
        out.push(s);
    }
}

/// Ends in `?`, ignoring closing quotes, brackets and emphasis marks.
fn is_question(sentence: &str) -> bool {
    sentence
        .trim_end_matches(['"', '\'', ')', '*', '_', '`'])
        .ends_with('?')
}

/// The text as lowercase words (letters, digits and apostrophes) joined by single spaces.
fn words(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Any cue appears as whole words, in any case.
fn has_cue(text: &str, cues: &[&str]) -> bool {
    let padded = format!(" {} ", words(text));
    cues.iter()
        .any(|cue| padded.contains(&format!(" {} ", words(cue))))
}

/// The text starts with a cue as whole words, in any case.
fn starts_with_cue(text: &str, cues: &[&str]) -> bool {
    let padded = format!("{} ", words(text));
    cues.iter()
        .any(|cue| padded.starts_with(&format!("{} ", words(cue))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{
        Activity, ActivityKind, PrBadge, PrInfo, SessionInfo, SessionState, SessionStatus,
    };
    use pooltime_plugin::{ToolCall, ToolStatus};
    use SessionState::{Blocked, Done, Working};

    fn sess(state: SessionState, needs: Option<&str>) -> FleetSession {
        FleetSession {
            machine: "homelab".into(),
            info: SessionInfo {
                session_id: "s1".into(),
                state,
                needs: needs.map(str::to_string),
                ..SessionInfo::default()
            },
        }
    }

    fn peek(said: &[&str]) -> Peek {
        Peek {
            session_id: "s1".into(),
            said: said.iter().map(|s| s.to_string()).collect(),
            last_text: said.last().map(|s| s.to_string()),
            transcript: true,
            ..Peek::default()
        }
    }

    fn activity(mut s: FleetSession, kind: ActivityKind) -> FleetSession {
        s.info.activity = Some(Activity {
            kind,
            ..Activity::default()
        });
        s
    }

    fn pr(state: &str) -> PrInfo {
        PrInfo {
            number: 7,
            state: state.into(),
            ..PrInfo::default()
        }
    }

    fn tool(status: ToolStatus) -> ToolCall {
        ToolCall {
            name: "Bash".into(),
            summary: "cargo test".into(),
            status,
        }
    }

    #[test]
    fn blocked_with_needs_is_a_question() {
        assert_eq!(
            suspect(&sess(Blocked, Some("Which region?"))),
            Some(StallKind::Question)
        );
    }

    #[test]
    fn blocked_without_needs_text_is_still_a_question() {
        assert_eq!(suspect(&sess(Blocked, None)), Some(StallKind::Question));
    }

    #[test]
    fn blocked_on_approval_is_permission() {
        assert_eq!(
            suspect(&sess(Blocked, Some("approve Bash: rm -rf build"))),
            Some(StallKind::Permission)
        );
    }

    #[test]
    fn permission_cues_match_in_any_case_and_after_whitespace() {
        for needs in [
            "Approve Bash: cargo test",
            "  allow Edit on src/main.rs",
            "PERMISSION needed to write the file",
            "Permission: read /etc/hosts",
            "Claude wants to run npm install",
            "claude WANTS TO RUN a command",
        ] {
            assert_eq!(
                suspect(&sess(Blocked, Some(needs))),
                Some(StallKind::Permission),
                "{needs}"
            );
        }
        for needs in ["Which region?", "Should I allow retries?", "Pick one"] {
            assert_eq!(
                suspect(&sess(Blocked, Some(needs))),
                Some(StallKind::Question),
                "{needs}"
            );
        }
    }

    #[test]
    fn working_waiting_status_counts_as_needing_input() {
        let mut s = sess(Working, Some("Which region?"));
        s.info.status = Some(SessionStatus::Waiting);
        assert_eq!(suspect(&s), Some(StallKind::Question));
    }

    #[test]
    fn done_with_open_pr_or_background_work_is_loose_ends() {
        let mut open = sess(Done, None);
        open.info.pr = Some(PrBadge {
            number: 7,
            url: "https://example.com/pr/7".into(),
            state: "open".into(),
        });
        assert_eq!(suspect(&open), Some(StallKind::LooseEnds));

        let mut draft = sess(Done, None);
        draft.info.prs = vec![pr("merged"), pr("draft")];
        assert_eq!(suspect(&draft), Some(StallKind::LooseEnds));

        let mut listed = sess(Done, None);
        listed.info.prs = vec![pr("open")];
        assert_eq!(suspect(&listed), Some(StallKind::LooseEnds));

        assert_eq!(
            suspect(&activity(sess(Done, None), ActivityKind::Background)),
            Some(StallKind::LooseEnds)
        );
    }

    #[test]
    fn done_with_only_closed_or_merged_prs_is_not_a_stall() {
        let mut s = sess(Done, None);
        s.info.pr = Some(PrBadge {
            number: 7,
            url: String::new(),
            state: "merged".into(),
        });
        s.info.prs = vec![pr("merged"), pr("closed"), pr("")];
        assert_eq!(suspect(&s), None);
        assert_eq!(suspect(&sess(Done, None)), None);
    }

    #[test]
    fn done_with_wakeup_is_not_a_stall() {
        assert_eq!(
            suspect(&activity(sess(Done, None), ActivityKind::Scheduled)),
            None
        );
        let mut s = activity(sess(Done, None), ActivityKind::Scheduled);
        s.info.prs = vec![pr("open")];
        assert_eq!(
            suspect(&s),
            None,
            "a scheduled wake-up wins over an open PR"
        );
    }

    #[test]
    fn working_is_not_suspected_from_state() {
        assert_eq!(suspect(&sess(Working, Some("Which region?"))), None);
        assert_eq!(suspect(&sess(Working, None)), None);
        assert_eq!(suspect(&sess(SessionState::Failed, None)), None);
        assert_eq!(suspect(&sess(SessionState::Stopped, None)), None);
    }

    #[test]
    fn without_a_transcript_confirm_is_suspect() {
        let no_transcript = Peek {
            transcript: false,
            ..peek(&["Want me to also add the migration guard?"])
        };
        assert_eq!(confirm(&sess(Done, None), &no_transcript), None);
        assert_eq!(
            confirm(&sess(Blocked, Some("approve Bash: ls")), &no_transcript),
            Some(StallKind::Permission)
        );
        let mut open = sess(Done, None);
        open.info.prs = vec![pr("open")];
        assert_eq!(confirm(&open, &no_transcript), Some(StallKind::LooseEnds));
        assert_eq!(
            confirm(&sess(Working, None), &Peek::default()),
            None,
            "a default peek has no transcript"
        );
    }

    #[test]
    fn blocked_confirms_as_suspected_even_with_an_open_question() {
        let p = Peek {
            question: Some(Default::default()),
            ..peek(&["Choosing a region."])
        };
        assert_eq!(
            confirm(&sess(Blocked, Some("Which region?")), &p),
            Some(StallKind::Question)
        );
        assert_eq!(
            confirm(&sess(Blocked, Some("approve Bash: ls")), &peek(&["x"])),
            Some(StallKind::Permission)
        );
    }

    #[test]
    fn done_ending_on_offer_is_an_offer() {
        let p = peek(&[
            "Tests pass and the PR is up.",
            "Want me to also add the migration guard?",
        ]);
        assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::Offer));
    }

    #[test]
    fn offer_cues_are_case_insensitive_and_use_the_final_sentence() {
        for last in [
            "Done. SHOULD I open a PR?",
            "All green. Shall I merge it?",
            "Built it. Would you like a summary of the changes?",
            "Fixed. Do you want me to release it?",
            "**Want me to bump the version?**",
        ] {
            assert_eq!(
                confirm(&sess(Done, None), &peek(&[last])),
                Some(StallKind::Offer),
                "{last}"
            );
        }
        // An offer earlier in the text, followed by a closing statement, is not an offer.
        assert_eq!(
            confirm(
                &sess(Done, None),
                &peek(&["Want me to bump the version? I did it anyway. All done."])
            ),
            None
        );
        // A question that is not an offer.
        assert_eq!(
            confirm(&sess(Done, None), &peek(&["Why did it fail? Unknown."])),
            None
        );
    }

    #[test]
    fn offer_falls_back_to_last_text_when_nothing_was_said() {
        let p = Peek {
            last_text: Some("Shall I continue with the next module?".into()),
            transcript: true,
            ..Peek::default()
        };
        assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::Offer));
    }

    #[test]
    fn done_ending_on_a_statement_is_not_a_stall() {
        assert_eq!(
            confirm(&sess(Done, None), &peek(&["Merged and released v1.2."])),
            None
        );
        assert_eq!(confirm(&sess(Done, None), &peek(&[])), None);
    }

    #[test]
    fn done_waiting_on_ci_or_the_merge_queue_is_waiting() {
        for last in [
            "PR is up. Waiting on CI to go green.",
            "Pushed. I am waiting for the checks to finish.",
            "It is in the merge queue now.",
            "Now we wait for CI to pass.",
        ] {
            assert_eq!(
                confirm(&sess(Done, None), &peek(&[last])),
                Some(StallKind::Waiting),
                "{last}"
            );
        }
    }

    #[test]
    fn waiting_is_not_reported_when_a_wakeup_is_scheduled() {
        let s = activity(sess(Done, None), ActivityKind::Scheduled);
        assert_eq!(confirm(&s, &peek(&["Waiting on CI to go green."])), None);
    }

    #[test]
    fn done_after_a_failed_tool_with_work_left_is_a_silent_end() {
        let mut p = peek(&["The build failed. Still need to fix the lint errors."]);
        p.tools = vec![tool(ToolStatus::Ok), tool(ToolStatus::Error)];
        assert_eq!(confirm(&sess(Done, None), &p), Some(StallKind::SilentEnd));

        for last in [
            "Stopped here. Remaining: update the docs.",
            "Left to do: the migration.",
            "Next I will wire the route.",
            "TODO: handle the empty case.",
        ] {
            let mut p = peek(&[last]);
            p.tools = vec![tool(ToolStatus::Error)];
            assert_eq!(
                confirm(&sess(Done, None), &p),
                Some(StallKind::SilentEnd),
                "{last}"
            );
        }
    }

    #[test]
    fn a_silent_end_needs_both_a_failed_last_tool_and_listed_work() {
        let mut ok_tool = peek(&["Still need to fix the lint errors."]);
        ok_tool.tools = vec![tool(ToolStatus::Error), tool(ToolStatus::Ok)];
        assert_eq!(confirm(&sess(Done, None), &ok_tool), None);

        let mut no_work = peek(&["The build failed."]);
        no_work.tools = vec![tool(ToolStatus::Error)];
        assert_eq!(confirm(&sess(Done, None), &no_work), None);

        let mut no_tools = peek(&["Still need to fix the lint errors."]);
        no_tools.tools = vec![];
        assert_eq!(confirm(&sess(Done, None), &no_tools), None);
    }

    #[test]
    fn done_with_wakeup_confirms_as_not_a_stall() {
        let s = activity(sess(Done, None), ActivityKind::Scheduled);
        assert_eq!(confirm(&s, &peek(&["Want me to continue?"])), None);
    }

    #[test]
    fn done_with_loose_ends_but_a_plain_last_text_stays_loose_ends() {
        let mut s = sess(Done, None);
        s.info.prs = vec![pr("open")];
        assert_eq!(
            confirm(&s, &peek(&["PR opened."])),
            Some(StallKind::LooseEnds)
        );
        // An offer outranks loose ends.
        assert_eq!(
            confirm(&s, &peek(&["PR opened. Want me to merge it?"])),
            Some(StallKind::Offer)
        );
    }

    #[test]
    fn working_text_with_a_buried_ask_is_a_buried_ask() {
        let p = peek(&[
            "Fixed the parser.",
            "Quick question for you: should the export include archived rows? I'll carry on with the UI meanwhile.",
        ]);
        assert_eq!(
            confirm(&sess(Working, None), &p),
            Some(StallKind::BuriedAsk)
        );
    }

    #[test]
    fn working_text_without_an_ask_is_not_a_stall() {
        let p = peek(&[
            "Fixed the parser.",
            "Why does this fail? Because the path is relative.",
        ]);
        assert_eq!(confirm(&sess(Working, None), &p), None);
        assert_eq!(confirm(&sess(Working, None), &peek(&[])), None);
    }

    #[test]
    fn working_but_waiting_for_input_confirms_as_a_question_not_a_buried_ask() {
        let mut s = sess(Working, Some("Which region?"));
        s.info.status = Some(SessionStatus::Waiting);
        let p = peek(&["Should I use the eu region? I'll wait."]);
        assert_eq!(confirm(&s, &p), Some(StallKind::Question));
    }

    #[test]
    fn stopped_sessions_do_not_produce_buried_asks() {
        let p = peek(&["Do you want the long form? Tell me."]);
        assert_eq!(confirm(&sess(SessionState::Stopped, None), &p), None);
    }

    #[test]
    fn buried_asks_are_found_in_working_text() {
        let q = owner_questions(&[
            "Fixed the parser.".into(),
            "Quick question for you: should the export include archived rows? I'll carry on with the UI meanwhile.".into(),
        ]);
        assert_eq!(q.len(), 1);
        assert!(q[0].contains("archived rows"));
        assert!(
            owner_questions(&["Why does this fail? Because the path is relative.".into()])
                .is_empty()
        );
    }

    #[test]
    fn buried_asks_need_a_cue_for_the_reader_and_no_answer() {
        // Rhetorical, answered in the next sentence, even with a reader cue.
        assert!(owner_questions(&[
            "Which one wins? Because the later write replaces the earlier one.".into()
        ])
        .is_empty());
        // No cue for the reader.
        assert!(owner_questions(&["Is the cache stale?".into()]).is_empty());
        // Statements, and a word that only contains a cue ("young").
        assert!(owner_questions(&["You can see the result above.".into()]).is_empty());
        assert!(owner_questions(&["Is the young cache stale?".into()]).is_empty());
        // Each cue on its own.
        for ask in [
            "Can you check the staging key?",
            "Please confirm the region?",
            "Should I drop the old table?",
            "Do you want the long form?",
            "Which branch is the base?",
            "Is that your intent?",
        ] {
            assert_eq!(
                owner_questions(&[ask.into()]),
                vec![ask.to_string()],
                "{ask}"
            );
        }
    }

    #[test]
    fn buried_asks_come_from_every_said_entry_in_order() {
        let q = owner_questions(&[
            "Should I rename it?".into(),
            "Done with that.".into(),
            "Can you send the key?\nAnd then which port?".into(),
        ]);
        assert_eq!(
            q,
            vec![
                "Should I rename it?".to_string(),
                "Can you send the key?".to_string(),
                "And then which port?".to_string(),
            ]
        );
        assert!(owner_questions(&[]).is_empty());
    }

    #[test]
    fn fingerprint_changes_when_owner_or_session_moves() {
        let a = fingerprint(&sess(Blocked, Some("q")), &peek(&["x"]));
        assert_eq!(a, fingerprint(&sess(Blocked, Some("q")), &peek(&["x"])));
        assert_ne!(
            a,
            fingerprint(&sess(Blocked, Some("q")), &peek(&["x", "y"]))
        );
        assert_ne!(
            a,
            fingerprint(
                &sess(Blocked, Some("q")),
                &Peek {
                    last_user_at: Some(5),
                    ..peek(&["x"])
                }
            )
        );
        assert_ne!(a, fingerprint(&sess(Blocked, Some("other")), &peek(&["x"])));
        assert_ne!(a, fingerprint(&sess(Blocked, None), &peek(&["x"])));
        let mut other = sess(Blocked, Some("q"));
        other.info.session_id = "s2".into();
        assert_ne!(a, fingerprint(&other, &peek(&["x"])));
    }

    #[test]
    fn fingerprint_separates_said_entries_and_fields() {
        let s = sess(Blocked, Some("q"));
        assert_ne!(
            fingerprint(&s, &peek(&["ab"])),
            fingerprint(&s, &peek(&["a", "b"]))
        );
        assert_ne!(
            fingerprint(&s, &peek(&["a", ""])),
            fingerprint(&s, &peek(&["a"]))
        );
        // Text cannot slide between needs and said.
        assert_ne!(
            fingerprint(&sess(Blocked, Some("qx")), &peek(&["y"])),
            fingerprint(&sess(Blocked, Some("q")), &peek(&["xy"]))
        );
        // No needs differs from empty needs.
        assert_ne!(
            fingerprint(&sess(Blocked, None), &peek(&["a"])),
            fingerprint(&sess(Blocked, Some("")), &peek(&["a"]))
        );
    }

    #[test]
    fn fingerprint_is_a_stable_hex_digest() {
        let fp = fingerprint(&sess(Blocked, Some("q")), &peek(&["x"]));
        assert_eq!(fp.len(), 64);
        assert!(fp.chars().all(|c| c.is_ascii_hexdigit()));
        // Stored in the db and compared across restarts: this value must never change.
        assert_eq!(
            fp,
            "4c6b3cfcf043f43210797ef824546f622f52a5826ab0dc55ce3f9d29665ca5b2"
        );
    }

    #[test]
    fn gate_waits_grace_and_resets_when_the_stall_changes() {
        let mut g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let t = Instant::now();
        assert!(!g.ripe("s", "k1", t));
        assert!(!g.ripe("s", "k1", t + Duration::from_secs(89)));
        assert!(g.ripe("s", "k1", t + Duration::from_secs(90)));
        assert!(!g.ripe("s", "k2", t + Duration::from_secs(91)));
        assert!(!g.ripe("s", "k2", t + Duration::from_secs(180)));
        assert!(g.ripe("s", "k2", t + Duration::from_secs(181)));
    }

    #[test]
    fn gate_tracks_sessions_separately() {
        let mut g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let t = Instant::now();
        assert!(!g.ripe("a", "k", t));
        assert!(!g.ripe("b", "k", t + Duration::from_secs(60)));
        assert!(g.ripe("a", "k", t + Duration::from_secs(90)));
        assert!(!g.ripe("b", "k", t + Duration::from_secs(90)));
    }

    #[test]
    fn forget_restarts_the_clock_and_frees_the_session() {
        let mut g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let t = Instant::now();
        assert!(!g.ripe("s", "k", t));
        assert!(g.ripe("s", "k", t + Duration::from_secs(100)));
        g.forget("s");
        // Seen anew: the clock starts at this call, not at `t`.
        assert!(!g.ripe("s", "k", t + Duration::from_secs(120)));
        assert!(g.ripe("s", "k", t + Duration::from_secs(210)));
        g.forget("never-seen");
    }

    #[test]
    fn owner_quiet_uses_the_latest_of_transcript_and_views() {
        let g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let now = 1_000_000_000;
        assert!(g.owner_quiet(Some(now - 601_000), None, now));
        assert!(!g.owner_quiet(Some(now - 601_000), Some(now - 60_000), now));
        assert!(g.owner_quiet(None, None, now));
    }

    #[test]
    fn owner_quiet_edges() {
        let g = Gate::new(Duration::from_secs(90), Duration::from_secs(600));
        let now = 1_000_000_000;
        assert!(
            g.owner_quiet(Some(now - 600_000), None, now),
            "exactly quiet"
        );
        assert!(!g.owner_quiet(Some(now - 599_999), None, now));
        assert!(g.owner_quiet(None, Some(now - 700_000), now));
        assert!(!g.owner_quiet(None, Some(now - 1), now));
        // A timestamp from the future (clock skew) counts as just now, never underflows.
        assert!(!g.owner_quiet(Some(now + 5_000), None, now));
    }
}
