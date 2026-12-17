//! What the assistant may do with a judge verdict. `decide` is the only place a reply is let
//! through, so the hard limits and the level and care rules live here as code, not as rules.

use crate::config::{Care, Level};
use crate::fleet::proto::{AskType, Confidence, JudgeVerdict, StallKind, Verdict};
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

/// Decides what to do with a verdict at this level and care, and how to file it.
///
/// Order: hard limits (held), then `Leave` (nothing), then a level below `Shadow` (held), then a
/// `Hold` verdict (held), then a missing or blank reply, then low confidence, then the level's
/// rules. `Off` and `Watch` never send (the loop does not call `decide` there, so this fails
/// closed). `Shadow` applies the autopilot rules at the same care and files what would have
/// happened as `WouldReply` or `WouldHold`.
pub fn decide(v: &JudgeVerdict, level: Level, care: Care) -> (Action, ItemKind) {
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
pub fn safe_would_send(v: &JudgeVerdict, care: Care) -> bool {
    matches!(decide(v, Level::Safe, care).0, Action::Send { .. })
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

    #[test]
    fn safe_would_send_follows_the_safe_rules_at_the_same_care() {
        let n = AskType::None;
        // An offer, high confidence, private and reversible: safe sends it.
        assert!(safe_would_send(
            &v(Reply, High, n, Offer, true, true, false),
            Care::Normal
        ));
        // A question autopilot would answer at normal care: safe would not.
        let q = v(Reply, High, n, Question, false, false, false);
        assert_eq!(
            decide(&q, Level::Shadow, Care::Normal).1,
            ItemKind::WouldReply
        );
        assert!(!safe_would_send(&q, Care::Normal));
        // A guess: never at safe.
        assert!(!safe_would_send(
            &v(Reply, Medium, n, Offer, true, true, false),
            Care::Relaxed
        ));
        // A hard limit: never.
        assert!(!safe_would_send(
            &v(Reply, High, Money, Offer, true, true, true),
            Care::Relaxed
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
