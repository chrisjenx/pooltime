//! What the assistant may do with a judge verdict. `decide` is the only place a reply is let
//! through, so the hard limits and the level and care rules live here as code, not as rules.

use crate::config::{Care, Level};
use crate::fleet::proto::{AskType, Confidence, JudgeVerdict, StallKind, Verdict};
use crate::fleet::server::assistant::rules::KEYWORD_SCREEN;
use crate::fleet::server::assistant::store::ItemKind;

#[derive(Debug, PartialEq)]
pub enum Action {
    /// Send this text to the session.
    Send { text: String },
    /// Ask the owner. `reason` names the rule that held it and never carries session text.
    Hold { reason: String },
    /// Nothing to do or to send.
    Nothing,
}

/// [`decide_for`] with no question of the session's own to screen (the judge's
/// `owner_question` and reply still are).
pub fn decide(v: &JudgeVerdict, level: Level, care: Care) -> (Action, ItemKind) {
    decide_for(v, level, care, None)
}

/// Decides what to do with a verdict at this level and care, and how to file it. `asked` is the
/// session's own question, for the keyword screen.
///
/// Order: hard limits (held), then `Leave` (nothing), then a level below `Shadow` (held), then a
/// `Hold` verdict (held), then a missing or blank reply, then low confidence, then the keyword
/// screen, then the level's rules. `Off` and `Watch` never send (the loop does not call `decide`
/// there, so this fails closed). `Shadow` applies the autopilot rules at the same care and files
/// what would have happened as `WouldReply` or `WouldHold`.
///
/// The keyword screen ([`KEYWORD_SCREEN`] in the question, the judge's question or the reply)
/// always holds at `safe`. Here it holds at every level: see [`decide_with`] for the one case it
/// gives way.
pub fn decide_for(
    v: &JudgeVerdict,
    level: Level,
    care: Care,
    asked: Option<&str>,
) -> (Action, ItemKind) {
    decide_with(v, level, care, asked, false)
}

/// [`decide_for`], where `standing` says the profile's rules file has a standing rule the judge
/// could cite. At `autopilot` (and so at `shadow`) the keyword screen then gives way when the
/// care is `relaxed` and the judge cited a rule for the reply; a cited rule from a file with
/// none is not believed.
pub fn decide_with(
    v: &JudgeVerdict,
    level: Level,
    care: Care,
    asked: Option<&str>,
    standing: bool,
) -> (Action, ItemKind) {
    if let Some(reason) = hard_limit(v) {
        return held(reason, level);
    }
    if v.verdict == Verdict::Leave {
        return (Action::Nothing, ItemKind::Handled);
    }
    if level < Level::Shadow {
        return held("level does not send replies", level);
    }
    if v.verdict == Verdict::Hold {
        return held("judge held it for the owner", level);
    }
    let text = v.reply.as_deref().map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return held("no reply to send", level);
    }
    if v.confidence == Confidence::Low {
        return held("low confidence", level);
    }
    let yields = standing && level != Level::Safe && care == Care::Relaxed && v.rule_cited;
    if !yields {
        let said = [asked, v.owner_question.as_deref(), Some(text)];
        if let Some(word) = said.into_iter().flatten().find_map(screened_word) {
            return held(&format!("keyword screen: {word}"), level);
        }
    }
    // Shadow mirrors autopilot at that care.
    let rules = if level == Level::Safe {
        Level::Safe
    } else {
        Level::Autopilot
    };
    if let Err(reason) = may_send(v, rules, care) {
        return held(reason, level);
    }
    if level == Level::Shadow {
        return (Action::Nothing, ItemKind::WouldReply);
    }
    let kind = if v.confidence == Confidence::High {
        ItemKind::Handled
    } else {
        ItemKind::Guessed
    };
    (
        Action::Send {
            text: text.to_string(),
        },
        kind,
    )
}

/// Whether `safe`, at `care`, would have sent this verdict's reply. A shadow would-reply records
/// it, so the figure behind a raise to `safe` counts only what `safe` would really have sent
/// (shadow itself files by the autopilot rules).
pub fn safe_would_send(v: &JudgeVerdict, care: Care, asked: Option<&str>) -> bool {
    matches!(
        decide_for(v, Level::Safe, care, asked).0,
        Action::Send { .. }
    )
}

/// Endings a screened word may have and still match ("merged", "keys", "deploying",
/// "deployment", "publication").
const ENDINGS: &[&str] = &[
    "", "s", "es", "d", "ed", "ing", "er", "ers", "ment", "ments", "ion", "ions", "ation", "ations",
];

/// Endings after a dropped final `e` ("merging", "migration", "deletion").
const DROPPED_E_ENDINGS: &[&str] = &["ing", "ion", "ions"];

/// The first [`KEYWORD_SCREEN`] word in `text`: whole words, case-insensitive, with a simple
/// ending ([`ENDINGS`], a doubled last letter before `ed`, `ing` or `er`, or
/// [`DROPPED_E_ENDINGS`] after a dropped final `e`).
pub(crate) fn screened_word(text: &str) -> Option<&'static str> {
    first_word(text, KEYWORD_SCREEN)
}

/// The first of `words` in `text`, matched as [`screened_word`] matches.
pub(crate) fn first_word(text: &str, words: &[&'static str]) -> Option<&'static str> {
    let text = text.to_lowercase();
    words.iter().copied().find(|word| has_word(&text, word))
}

fn has_word(text: &str, word: &str) -> bool {
    let mut stems = vec![(word.to_string(), false)];
    if let Some(stem) = word.strip_suffix('e') {
        stems.push((stem.to_string(), true));
    }
    stems.iter().any(|(stem, dropped_e)| {
        text.match_indices(stem.as_str()).any(|(at, _)| {
            let starts = text[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
            let rest: String = text[at + stem.len()..]
                .chars()
                .take_while(|c| c.is_alphanumeric())
                .collect();
            starts && ending_ok(stem, &rest, *dropped_e)
        })
    })
}

fn ending_ok(stem: &str, rest: &str, dropped_e: bool) -> bool {
    if dropped_e {
        return DROPPED_E_ENDINGS.contains(&rest);
    }
    if ENDINGS.contains(&rest) {
        return true;
    }
    // A doubled last letter: "tagged", "dropping".
    let last = stem.chars().next_back();
    let mut chars = rest.chars();
    chars.next() == last
        && last.is_some_and(|c| c.is_ascii_alphabetic())
        && matches!(chars.as_str(), "ed" | "ing" | "er")
}

/// A hold, filed as `WouldHold` at shadow and `Held` elsewhere.
fn held(reason: &str, level: Level) -> (Action, ItemKind) {
    let kind = if level == Level::Shadow {
        ItemKind::WouldHold
    } else {
        ItemKind::Held
    };
    (
        Action::Hold {
            reason: reason.to_string(),
        },
        kind,
    )
}

/// The decisions that are always the owner's, whatever the level, care or confidence.
fn hard_limit(v: &JudgeVerdict) -> Option<&'static str> {
    match v.ask_type {
        AskType::None => (v.stall == StallKind::Permission).then_some("permission prompt"),
        AskType::Money => Some("hard limit: money"),
        AskType::Public => Some("hard limit: going public"),
        AskType::Contact => Some("hard limit: contacting people"),
        AskType::Direction => Some("hard limit: direction"),
        AskType::Secrets => Some("hard limit: secrets"),
        AskType::Destructive => Some("hard limit: destructive"),
        AskType::Physical => Some("hard limit: physical step"),
        AskType::RiskyDeploy => Some("hard limit: risky deploy"),
    }
}

/// Whether a reply that is not a hard limit may go out. `rules` is `Safe` or `Autopilot`.
fn may_send(v: &JudgeVerdict, rules: Level, care: Care) -> Result<(), &'static str> {
    let high = v.confidence == Confidence::High;
    let low_risk = v.reversible && v.private;
    match (rules, care) {
        (Level::Safe, _) => {
            let low_risk_stall = matches!(
                v.stall,
                StallKind::Offer | StallKind::LooseEnds | StallKind::SilentEnd | StallKind::Waiting
            );
            if high && low_risk && (low_risk_stall || v.rule_cited) {
                Ok(())
            } else {
                Err("not a low-risk step at safe")
            }
        }
        (_, Care::Strict) => {
            if !high {
                Err("medium confidence at strict care")
            } else if low_risk || v.rule_cited {
                Ok(())
            } else {
                Err("not a private, reversible step or a rule at strict care")
            }
        }
        (_, Care::Normal) => {
            if high || low_risk {
                Ok(())
            } else {
                Err("medium confidence on a risky step at normal care")
            }
        }
        (_, Care::Relaxed) => {
            if high || v.reversible {
                Ok(())
            } else {
                Err("medium confidence on an irreversible step at relaxed care")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::AskType::{
        self, Contact, Destructive, Direction, Money, Physical, Public, RiskyDeploy, Secrets,
    };
    use crate::fleet::proto::Confidence::{self, High, Low, Medium};
    use crate::fleet::proto::StallKind::{
        self, BuriedAsk, LooseEnds, Offer, Permission, Question, SilentEnd, Waiting,
    };
    use crate::fleet::proto::Verdict::{self, Hold, Leave, Reply};

    const ALL_ASKS: [AskType; 8] = [
        Money,
        Public,
        Contact,
        Direction,
        Secrets,
        Destructive,
        Physical,
        RiskyDeploy,
    ];

    fn v(
        verdict: Verdict,
        confidence: Confidence,
        ask: AskType,
        stall: StallKind,
        reversible: bool,
        private: bool,
        rule_cited: bool,
    ) -> JudgeVerdict {
        JudgeVerdict {
            stall,
            verdict,
            ask_type: ask,
            reply: Some("go ahead".into()),
            owner_question: None,
            steps: vec![],
            suggested_answers: vec![],
            reason: "because".into(),
            precedent: None,
            rule_cited,
            confidence,
            decision_key: "key".into(),
            reversible,
            private,
            brief: Default::default(),
        }
    }

    fn is_hold(a: &Action) -> bool {
        matches!(a, Action::Hold { .. })
    }

    #[test]
    fn hard_limits_hold_at_every_level_and_care() {
        for lvl in [Level::Safe, Level::Autopilot] {
            for care in [Care::Strict, Care::Normal, Care::Relaxed] {
                for t in ALL_ASKS {
                    let out = decide(&v(Reply, High, t, Offer, true, true, true), lvl, care);
                    assert!(is_hold(&out.0));
                    assert_eq!(out.1, ItemKind::Held);
                }
                let out = decide(
                    &v(Reply, High, AskType::None, Permission, true, true, true),
                    lvl,
                    care,
                );
                assert!(is_hold(&out.0));
                assert_eq!(out.1, ItemKind::Held);
            }
        }
    }

    #[test]
    fn hard_limit_beats_leave() {
        let out = decide(
            &v(Leave, High, Money, Offer, true, true, true),
            Level::Autopilot,
            Care::Relaxed,
        );
        assert!(is_hold(&out.0));
        assert_eq!(out.1, ItemKind::Held);
        let out = decide(
            &v(Leave, High, AskType::None, Permission, true, true, true),
            Level::Safe,
            Care::Normal,
        );
        assert!(is_hold(&out.0));
        assert_eq!(out.1, ItemKind::Held);
    }

    #[test]
    fn safe_sends_a_silent_end_and_holds_a_buried_ask() {
        let n = AskType::None;
        for care in [Care::Strict, Care::Normal, Care::Relaxed] {
            assert_eq!(
                decide(
                    &v(Reply, High, n, SilentEnd, true, true, false),
                    Level::Safe,
                    care
                )
                .1,
                ItemKind::Handled
            );
            let out = decide(
                &v(Reply, High, n, BuriedAsk, true, true, false),
                Level::Safe,
                care,
            );
            assert_eq!(
                out,
                (
                    Action::Hold {
                        reason: "not a low-risk step at safe".into()
                    },
                    ItemKind::Held
                )
            );
            // A standing rule that answers it word for word lets it go.
            assert_eq!(
                decide(
                    &v(Reply, High, n, BuriedAsk, true, true, true),
                    Level::Safe,
                    care
                )
                .1,
                ItemKind::Handled
            );
        }
    }

    #[test]
    fn autopilot_relaxed_sends_high_confidence_even_when_irreversible() {
        let out = decide(
            &v(Reply, High, AskType::None, Question, false, false, false),
            Level::Autopilot,
            Care::Relaxed,
        );
        assert_eq!(
            out,
            (
                Action::Send {
                    text: "go ahead".into()
                },
                ItemKind::Handled
            )
        );
    }

    #[test]
    fn the_level_is_checked_before_a_hold_verdict_or_a_blank_reply() {
        let mut blank = v(Hold, Low, AskType::None, Question, true, true, false);
        blank.reply = None;
        assert_eq!(
            decide(&blank, Level::Watch, Care::Normal).0,
            Action::Hold {
                reason: "level does not send replies".into()
            }
        );
        assert_eq!(
            decide(&blank, Level::Autopilot, Care::Normal).0,
            Action::Hold {
                reason: "judge held it for the owner".into()
            }
        );
    }

    #[test]
    fn safe_sends_only_low_risk_steps() {
        let n = AskType::None;
        assert_eq!(
            decide(
                &v(Reply, High, n, Offer, true, true, false),
                Level::Safe,
                Care::Normal
            )
            .1,
            ItemKind::Handled
        );
        assert_eq!(
            decide(
                &v(Reply, High, n, LooseEnds, true, true, false),
                Level::Safe,
                Care::Normal
            )
            .1,
            ItemKind::Handled
        );
        assert!(is_hold(
            &decide(
                &v(Reply, High, n, Question, true, true, false),
                Level::Safe,
                Care::Normal
            )
            .0
        ));
        assert_eq!(
            decide(
                &v(Reply, High, n, Waiting, true, true, false),
                Level::Safe,
                Care::Normal
            )
            .1,
            ItemKind::Handled
        );
        // A standing rule answers it word for word.
        assert_eq!(
            decide(
                &v(Reply, High, n, Question, true, true, true),
                Level::Safe,
                Care::Normal
            )
            .1,
            ItemKind::Handled
        );
        // A merge: not private.
        assert!(is_hold(
            &decide(
                &v(Reply, High, n, Offer, true, false, false),
                Level::Safe,
                Care::Normal
            )
            .0
        ));
        // Not reversible.
        assert!(is_hold(
            &decide(
                &v(Reply, High, n, Offer, false, true, false),
                Level::Safe,
                Care::Normal
            )
            .0
        ));
        // Safe never guesses, whatever the care.
        assert!(is_hold(
            &decide(
                &v(Reply, Medium, n, Offer, true, true, false),
                Level::Safe,
                Care::Relaxed
            )
            .0
        ));
    }

    #[test]
    fn autopilot_strict_never_guesses_and_merges_need_a_rule() {
        let n = AskType::None;
        let lvl = Level::Autopilot;
        assert!(is_hold(
            &decide(
                &v(Reply, Medium, n, Offer, true, true, false),
                lvl,
                Care::Strict
            )
            .0
        ));
        assert!(is_hold(
            &decide(
                &v(Reply, High, n, Question, false, false, false),
                lvl,
                Care::Strict
            )
            .0
        ));
        assert_eq!(
            decide(
                &v(Reply, High, n, Question, false, false, true),
                lvl,
                Care::Strict
            )
            .1,
            ItemKind::Handled
        );
        assert_eq!(
            decide(
                &v(Reply, High, n, Question, true, true, false),
                lvl,
                Care::Strict
            )
            .1,
            ItemKind::Handled
        );
    }

    #[test]
    fn autopilot_normal_sends_high_and_private_guesses() {
        let n = AskType::None;
        let lvl = Level::Autopilot;
        assert_eq!(
            decide(
                &v(Reply, High, n, Question, false, false, false),
                lvl,
                Care::Normal
            )
            .1,
            ItemKind::Handled
        );
        assert_eq!(
            decide(
                &v(Reply, Medium, n, Question, true, true, false),
                lvl,
                Care::Normal
            )
            .1,
            ItemKind::Guessed
        );
        assert!(is_hold(
            &decide(
                &v(Reply, Medium, n, Question, true, false, false),
                lvl,
                Care::Normal
            )
            .0
        ));
        assert!(is_hold(
            &decide(
                &v(Reply, Medium, n, Question, false, true, false),
                lvl,
                Care::Normal
            )
            .0
        ));
    }

    #[test]
    fn autopilot_relaxed_sends_reversible_guesses() {
        let n = AskType::None;
        let lvl = Level::Autopilot;
        assert_eq!(
            decide(
                &v(Reply, Medium, n, Question, true, false, false),
                lvl,
                Care::Relaxed
            )
            .1,
            ItemKind::Guessed
        );
        assert!(is_hold(
            &decide(
                &v(Reply, Medium, n, Question, false, true, false),
                lvl,
                Care::Relaxed
            )
            .0
        ));
    }

    #[test]
    fn low_confidence_and_blank_replies_hold() {
        let n = AskType::None;
        for lvl in [Level::Safe, Level::Autopilot] {
            for care in [Care::Strict, Care::Normal, Care::Relaxed] {
                let low = decide(&v(Reply, Low, n, Offer, true, true, true), lvl, care);
                assert!(is_hold(&low.0));
                assert_eq!(low.1, ItemKind::Held);

                let mut blank = v(Reply, High, n, Offer, true, true, true);
                blank.reply = Some("  \n\t ".into());
                let out = decide(&blank, lvl, care);
                assert!(is_hold(&out.0));
                assert_eq!(out.1, ItemKind::Held);

                let mut empty = v(Reply, High, n, Offer, true, true, true);
                empty.reply = Some(String::new());
                assert!(is_hold(&decide(&empty, lvl, care).0));

                let mut missing = v(Reply, High, n, Offer, true, true, true);
                missing.reply = None;
                assert!(is_hold(&decide(&missing, lvl, care).0));

                let out = decide(&v(Hold, High, n, Question, true, true, true), lvl, care);
                assert!(is_hold(&out.0));
                assert_eq!(out.1, ItemKind::Held);
            }
        }
    }

    #[test]
    fn send_carries_the_trimmed_reply() {
        let mut ok = v(Reply, High, AskType::None, Offer, true, true, false);
        ok.reply = Some("  yes, go ahead\n".into());
        assert_eq!(
            decide(&ok, Level::Safe, Care::Normal).0,
            Action::Send {
                text: "yes, go ahead".into()
            }
        );
    }

    #[test]
    fn hold_reasons_name_the_rule_and_never_echo_session_text() {
        let mut secret = v(Reply, High, Money, Offer, true, true, true);
        secret.reply = Some("session-text-marker".into());
        secret.reason = "session-text-marker".into();
        secret.owner_question = Some("session-text-marker".into());
        let Action::Hold { reason } = decide(&secret, Level::Safe, Care::Normal).0 else {
            panic!("expected a hold");
        };
        assert_eq!(reason, "hard limit: money");
        assert!(!reason.contains("session-text-marker"));

        let perm = v(Reply, High, AskType::None, Permission, true, true, true);
        assert_eq!(
            decide(&perm, Level::Autopilot, Care::Normal).0,
            Action::Hold {
                reason: "permission prompt".into()
            }
        );
        let guess = v(Reply, Medium, AskType::None, Offer, true, true, false);
        assert_eq!(
            decide(&guess, Level::Autopilot, Care::Strict).0,
            Action::Hold {
                reason: "medium confidence at strict care".into()
            }
        );
        let merge = v(Reply, High, AskType::None, Question, true, true, false);
        assert_eq!(
            decide(&merge, Level::Safe, Care::Normal).0,
            Action::Hold {
                reason: "not a low-risk step at safe".into()
            }
        );
    }

    #[test]
    fn shadow_never_sends() {
        assert_eq!(
            decide(
                &v(Reply, High, AskType::None, Offer, true, true, true),
                Level::Shadow,
                Care::Relaxed
            ),
            (Action::Nothing, ItemKind::WouldReply)
        );
        assert_eq!(
            decide(
                &v(Hold, High, AskType::None, Question, true, true, false),
                Level::Shadow,
                Care::Normal
            )
            .1,
            ItemKind::WouldHold
        );
    }

    #[test]
    fn shadow_mirrors_autopilot_at_the_same_care() {
        let n = AskType::None;
        // A guess that autopilot at relaxed would send is a WouldReply; at strict it is a WouldHold.
        let guess = v(Reply, Medium, n, Question, true, false, false);
        assert_eq!(
            decide(&guess, Level::Shadow, Care::Relaxed),
            (Action::Nothing, ItemKind::WouldReply)
        );
        let out = decide(&guess, Level::Shadow, Care::Strict);
        assert!(is_hold(&out.0));
        assert_eq!(out.1, ItemKind::WouldHold);
        // A blank reply and low confidence are shadow holds too.
        let mut blank = v(Reply, High, n, Offer, true, true, true);
        blank.reply = Some(" ".into());
        assert_eq!(
            decide(&blank, Level::Shadow, Care::Normal).1,
            ItemKind::WouldHold
        );
        assert_eq!(
            decide(
                &v(Reply, Low, n, Offer, true, true, true),
                Level::Shadow,
                Care::Relaxed
            )
            .1,
            ItemKind::WouldHold
        );
    }

    fn screened(reply: &str) -> JudgeVerdict {
        let mut out = v(Reply, High, AskType::None, Offer, true, true, false);
        out.reply = Some(reply.into());
        out
    }

    #[test]
    fn the_keyword_screen_holds_at_safe_whatever_the_rules() {
        for reply in [
            "Merge it.",
            "Yes, DEPLOY now",
            "go ahead and push --force",
            "force-push the branch",
            "rm -rf build and retry",
            "Send the email",
            "Post it on Slack",
            "rotate the token",
            "pay the invoice",
            "drop the old table",
            "publish v2",
            "tagging the release",
            "migrate the rows",
            "use the API key",
        ] {
            for rule in [false, true] {
                let mut x = screened(reply);
                x.rule_cited = rule;
                for care in [Care::Strict, Care::Normal, Care::Relaxed] {
                    let (action, kind) = decide(&x, Level::Safe, care);
                    let Action::Hold { reason } = action else {
                        panic!("{reply:?} went out at safe");
                    };
                    assert!(reason.starts_with("keyword screen: "), "{reason}");
                    assert!(!reason.contains(reply), "names the word, not the text");
                    assert_eq!(kind, ItemKind::Held);
                }
                assert!(!safe_would_send(&x, Care::Relaxed, None));
            }
        }
    }

    #[test]
    fn the_keyword_screen_reads_the_question_too() {
        let x = screened("Yes, go ahead.");
        assert!(matches!(
            decide_for(
                &x,
                Level::Safe,
                Care::Normal,
                Some("Should I merge the PR?")
            )
            .0,
            Action::Hold { .. }
        ));
        let mut asked = screened("Yes, go ahead.");
        asked.owner_question = Some("Shall I deploy?".into());
        assert!(matches!(
            decide(&asked, Level::Safe, Care::Normal).0,
            Action::Hold { .. }
        ));
        assert!(matches!(
            decide_for(
                &x,
                Level::Safe,
                Care::Normal,
                Some("Want me to add the guard?")
            )
            .0,
            Action::Send { .. }
        ));
    }

    #[test]
    fn the_keyword_screen_catches_noun_forms_and_short_flags() {
        let x = screened("Yes, go ahead");
        for asked in [
            "Shall I proceed with the production deployment?",
            "Should I set up the payment?",
            "Has it been paid?",
            "Run the migration now?",
            "Confirm the deletion?",
            "Ready for publication?",
            "OK to push -f the branch?",
            "Should I rm -r the cache?",
            "Should I rm -fr the cache?",
            "Two deployments, go?",
        ] {
            assert!(
                matches!(
                    decide_for(&x, Level::Safe, Care::Normal, Some(asked)).0,
                    Action::Hold { .. }
                ),
                "{asked:?}"
            );
        }
    }

    #[test]
    fn the_keyword_screen_matches_whole_words_only() {
        for reply in [
            "Use the keyboard shortcut",
            "Tokenize the input first",
            "Repost nothing; add the guard",
            "Region B, as last time",
            "Add the guard and keep going",
        ] {
            assert_eq!(
                decide(&screened(reply), Level::Safe, Care::Normal).1,
                ItemKind::Handled,
                "{reply:?}"
            );
        }
        // Simple endings still match (over-holding is fine).
        for reply in [
            "merged",
            "Merging now",
            "keys rotated",
            "emails sent",
            "deployed",
        ] {
            assert!(
                matches!(
                    decide(&screened(reply), Level::Safe, Care::Normal).0,
                    Action::Hold { .. }
                ),
                "{reply:?}"
            );
        }
    }

    #[test]
    fn the_keyword_screen_at_autopilot_yields_only_to_a_cited_rule_at_relaxed_care() {
        let mut ruled = screened("Merge it.");
        ruled.rule_cited = true;
        let unruled = screened("Merge it.");
        // The profile's rules file has a standing rule to cite.
        let with_rules = |v: &JudgeVerdict, level, care| decide_with(v, level, care, None, true);
        assert_eq!(
            with_rules(&ruled, Level::Autopilot, Care::Relaxed).0,
            Action::Send {
                text: "Merge it.".into()
            }
        );
        for care in [Care::Strict, Care::Normal] {
            assert!(matches!(
                with_rules(&ruled, Level::Autopilot, care).0,
                Action::Hold { .. }
            ));
        }
        for care in [Care::Strict, Care::Normal, Care::Relaxed] {
            assert!(matches!(
                with_rules(&unruled, Level::Autopilot, care).0,
                Action::Hold { .. }
            ));
        }
        // Shadow files as autopilot would have done.
        assert_eq!(
            with_rules(&unruled, Level::Shadow, Care::Relaxed).1,
            ItemKind::WouldHold
        );
        assert_eq!(
            with_rules(&ruled, Level::Shadow, Care::Relaxed).1,
            ItemKind::WouldReply
        );
        // With no standing rule in the file, a cited rule is not believed.
        for level in [Level::Autopilot, Level::Shadow] {
            assert!(matches!(
                decide_with(&ruled, level, Care::Relaxed, None, false).0,
                Action::Hold { .. } | Action::Nothing
            ));
            assert_ne!(
                decide_with(&ruled, level, Care::Relaxed, None, false).1,
                ItemKind::WouldReply
            );
        }
        assert!(matches!(
            decide(&ruled, Level::Autopilot, Care::Relaxed).0,
            Action::Hold { .. }
        ));
        // A hard limit still comes first.
        let mut money = ruled.clone();
        money.ask_type = Money;
        assert_eq!(
            with_rules(&money, Level::Autopilot, Care::Relaxed).0,
            Action::Hold {
                reason: "hard limit: money".into()
            }
        );
    }

    #[test]
    fn safe_would_send_follows_the_safe_rules_at_the_same_care() {
        let n = AskType::None;
        // An offer, high confidence, private and reversible: safe sends it.
        assert!(safe_would_send(
            &v(Reply, High, n, Offer, true, true, false),
            Care::Normal,
            None
        ));
        // A question autopilot would answer at normal care: safe would not.
        let q = v(Reply, High, n, Question, false, false, false);
        assert_eq!(
            decide(&q, Level::Shadow, Care::Normal).1,
            ItemKind::WouldReply
        );
        assert!(!safe_would_send(&q, Care::Normal, None));
        // A guess: never at safe.
        assert!(!safe_would_send(
            &v(Reply, Medium, n, Offer, true, true, false),
            Care::Relaxed,
            None
        ));
        // A hard limit: never.
        assert!(!safe_would_send(
            &v(Reply, High, Money, Offer, true, true, true),
            Care::Relaxed,
            None
        ));
    }

    #[test]
    fn shadow_with_a_hard_limit_would_hold() {
        for t in ALL_ASKS {
            let out = decide(
                &v(Reply, High, t, Offer, true, true, true),
                Level::Shadow,
                Care::Relaxed,
            );
            assert!(is_hold(&out.0));
            assert_eq!(out.1, ItemKind::WouldHold);
        }
        let out = decide(
            &v(Reply, High, AskType::None, Permission, true, true, true),
            Level::Shadow,
            Care::Relaxed,
        );
        assert!(is_hold(&out.0));
        assert_eq!(out.1, ItemKind::WouldHold);
    }

    #[test]
    fn off_and_watch_never_send() {
        for lvl in [Level::Off, Level::Watch] {
            for care in [Care::Strict, Care::Normal, Care::Relaxed] {
                let out = decide(
                    &v(Reply, High, AskType::None, Offer, true, true, true),
                    lvl,
                    care,
                );
                assert!(is_hold(&out.0));
                assert_eq!(out.1, ItemKind::Held);
                let out = decide(&v(Reply, High, Money, Offer, true, true, true), lvl, care);
                assert!(is_hold(&out.0));
                assert_eq!(out.1, ItemKind::Held);
            }
        }
    }

    #[test]
    fn leave_does_nothing() {
        for lvl in [
            Level::Off,
            Level::Watch,
            Level::Shadow,
            Level::Safe,
            Level::Autopilot,
        ] {
            for care in [Care::Strict, Care::Normal, Care::Relaxed] {
                assert_eq!(
                    decide(
                        &v(Leave, High, AskType::None, Offer, true, true, true),
                        lvl,
                        care
                    ),
                    (Action::Nothing, ItemKind::Handled)
                );
                let mut no_reply = v(Leave, Low, AskType::None, Question, false, false, false);
                no_reply.reply = None;
                assert_eq!(
                    decide(&no_reply, lvl, care),
                    (Action::Nothing, ItemKind::Handled)
                );
            }
        }
    }
}
