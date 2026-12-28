//! Which level and care a session runs at, and when the track record suggests changing it.

use serde::{Deserialize, Serialize};

use crate::config::{Care, Level, ProfilePolicy};
use crate::fleet::server::assistant::store::{Figures, Setting};

/// Shadow decisions (or kept sends) needed before a raise is suggested; also how much more of
/// them a dismissed raise needs before it is suggested again.
const MIN_SAMPLE: u32 = 15;
/// Share of shadow decisions that must match the owner's, in percent.
const MIN_MATCH_PERCENT: u32 = 90;

/// The level and care a session runs at. Each comes from the session's setting, else the
/// project's, else the profile's default; the level is then capped at the profile's `max_level`
/// and, while paused, at `shadow`. Care is never capped.
pub fn resolve(
    session: Option<&Setting>,
    project: Option<&Setting>,
    policy: &ProfilePolicy,
    paused: bool,
) -> (Level, Care) {
    let level = chosen(session, project, policy);
    let care = session
        .and_then(|s| s.care)
        .or_else(|| project.and_then(|p| p.care))
        .unwrap_or(policy.default_care);
    let mut level = level.min(policy.max_level);
    if paused {
        level = level.min(Level::Shadow);
    }
    (level, care)
}

/// The level the owner set for a session, its project or its profile's default, before any cap.
pub fn chosen(
    session: Option<&Setting>,
    project: Option<&Setting>,
    policy: &ProfilePolicy,
) -> Level {
    session
        .and_then(|s| s.level)
        .or_else(|| project.and_then(|p| p.level))
        .unwrap_or(policy.default_level)
}

/// A change of level the track record argues for. Serialized as `{"raise": "safe"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Suggestion {
    Raise(Level),
    Lower(Level),
}

/// At most one suggestion from the figures the caller passes: those of the last 14 days, and
/// only since the project's level was last set (figures from another level never argue for or
/// against this one). Lowering beats raising, and an undo or a wrong send blocks any raise. The
/// caller drops a raise above the profile's `max_level`.
///
/// - `shadow` to `safe`: at least 15 would-replies that `safe` would have sent too, at least 90 %
///   of them matched by an owner answer known not to be of an always-ask type, and none (matched
///   or not) where the owner's answer was of an always-ask type.
/// - `safe` to `autopilot`: at least 15 sent replies the owner confirmed ("kept"); replies
///   nobody reviewed never count.
pub fn suggest(level: Level, f: &Figures) -> Option<Suggestion> {
    let clean = f.undone + f.wrong == 0;
    match level {
        Level::Off | Level::Watch => None,
        Level::Shadow => {
            let total = f.safe_matched + f.safe_differed;
            (clean
                && total >= MIN_SAMPLE
                && f.safe_matched * 100 >= MIN_MATCH_PERCENT * total
                && f.differed_always_ask == 0
                && f.safe_always_ask == 0)
                .then_some(Suggestion::Raise(Level::Safe))
        }
        Level::Safe => {
            if !clean {
                Some(Suggestion::Lower(Level::Shadow))
            } else {
                (f.kept >= MIN_SAMPLE).then_some(Suggestion::Raise(Level::Autopilot))
            }
        }
        Level::Autopilot => (!clean).then_some(Suggestion::Lower(Level::Safe)),
    }
}

/// What was last said (or dismissed) of a project's suggestion, kept per profile and project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Noted {
    pub suggestion: Suggestion,
    /// The figure it rested on then ([`basis`]).
    pub basis: u32,
    #[serde(default)]
    pub dismissed: bool,
}

/// The figure a suggestion rests on: the decisions counted for a raise, the undone and wrong
/// sends for a lowering.
pub fn basis(s: Suggestion, f: &Figures) -> u32 {
    match s {
        Suggestion::Raise(Level::Safe) => f.safe_matched + f.safe_differed,
        Suggestion::Raise(_) => f.kept,
        Suggestion::Lower(_) => f.undone + f.wrong,
    }
}

/// Whether `s` is worth saying (again) after `prev`: a different suggestion, or the same one
/// with materially more behind it (15 more decisions for a raise, one more undo or wrong send
/// for a lowering).
pub fn is_news(prev: Option<&Noted>, s: Suggestion, f: &Figures) -> bool {
    let Some(prev) = prev else { return true };
    if prev.suggestion != s {
        return true;
    }
    let step = match s {
        Suggestion::Raise(_) => MIN_SAMPLE,
        Suggestion::Lower(_) => 1,
    };
    basis(s, f) >= prev.basis.saturating_add(step)
}

/// The suggestion a view should show: `s`, unless the owner dismissed it and nothing material
/// changed since.
pub fn shown(prev: Option<&Noted>, s: Suggestion, f: &Figures) -> bool {
    match prev {
        Some(p) if p.dismissed => is_news(Some(p), s, f),
        _ => true,
    }
}

/// The key a project's [`Noted`] is kept under.
pub fn note_key(profile: &str, project: &str) -> String {
    format!("suggestion/{profile}\u{1f}{project}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AssistantCfg, Care, Level, ProfileCfg, ProfilePolicy};
    use crate::fleet::server::assistant::store::{Figures, Setting};

    fn set(level: Option<Level>, care: Option<Care>) -> Setting {
        Setting {
            level,
            care,
            set_at: 0,
        }
    }
    fn figs(matched: u32, differed: u32, differed_always_ask: u32) -> Figures {
        Figures {
            safe_matched: matched,
            safe_differed: differed,
            shadow_matched: matched,
            shadow_differed: differed,
            differed_always_ask,
            ..Default::default()
        }
    }
    fn pooled() -> ProfilePolicy {
        AssistantCfg::default().policy(Some("default"), true)
    }
    fn work_default() -> ProfilePolicy {
        AssistantCfg::default().policy(Some("claude-work"), false)
    }
    fn work_raised(l: Level) -> ProfilePolicy {
        let mut cfg = AssistantCfg::default();
        cfg.profiles.insert(
            "claude-work".into(),
            ProfileCfg {
                max_level: Some(l),
                ..Default::default()
            },
        );
        cfg.policy(Some("claude-work"), false)
    }

    #[test]
    fn defaults_apply_with_no_settings() {
        assert_eq!(
            resolve(None, None, &pooled(), false),
            (Level::Watch, Care::Normal)
        );
    }
    #[test]
    fn project_setting_applies_and_session_overrides_it() {
        let p = set(Some(Level::Autopilot), Some(Care::Strict));
        assert_eq!(
            resolve(None, Some(&p), &pooled(), false),
            (Level::Autopilot, Care::Strict)
        );
        let s = set(Some(Level::Watch), None);
        assert_eq!(
            resolve(Some(&s), Some(&p), &pooled(), false),
            (Level::Watch, Care::Strict)
        );
        let s = set(Some(Level::Safe), None);
        assert_eq!(resolve(Some(&s), None, &pooled(), false).0, Level::Safe);
    }
    #[test]
    fn session_care_overrides_project_care_independently_of_level() {
        let p = set(Some(Level::Safe), Some(Care::Strict));
        let s = set(None, Some(Care::Relaxed));
        assert_eq!(
            resolve(Some(&s), Some(&p), &pooled(), false),
            (Level::Safe, Care::Relaxed)
        );
    }
    #[test]
    fn profile_max_level_wins() {
        let p = set(Some(Level::Autopilot), None);
        assert_eq!(
            resolve(None, Some(&p), &work_default(), false).0,
            Level::Off
        );
        assert_eq!(
            resolve(None, Some(&p), &work_raised(Level::Safe), false).0,
            Level::Safe
        );
    }
    #[test]
    fn profile_defaults_apply_without_settings() {
        let mut cfg = AssistantCfg::default();
        cfg.profiles.insert(
            "claude-work".into(),
            ProfileCfg {
                max_level: Some(Level::Autopilot),
                default_care: Some(Care::Strict),
                ..Default::default()
            },
        );
        let policy = cfg.policy(Some("claude-work"), false);
        assert_eq!(
            resolve(None, None, &policy, false),
            (Level::Watch, Care::Strict)
        );
    }
    #[test]
    fn care_is_never_capped_by_max_level_or_pause() {
        let p = set(Some(Level::Autopilot), Some(Care::Relaxed));
        assert_eq!(
            resolve(None, Some(&p), &work_default(), true),
            (Level::Off, Care::Relaxed)
        );
    }
    #[test]
    fn pause_caps_at_shadow_but_never_raises() {
        let p = set(Some(Level::Autopilot), None);
        assert_eq!(resolve(None, Some(&p), &pooled(), true).0, Level::Shadow);
        assert_eq!(resolve(None, None, &pooled(), true).0, Level::Watch);
    }
    #[test]
    fn shadow_suggests_safe_after_15_at_90_percent() {
        assert_eq!(suggest(Level::Shadow, &figs(14, 0, 0)), None);
        assert_eq!(
            suggest(Level::Shadow, &figs(14, 1, 0)),
            Some(Suggestion::Raise(Level::Safe))
        );
        assert_eq!(suggest(Level::Shadow, &figs(13, 2, 0)), None);
        assert_eq!(suggest(Level::Shadow, &figs(18, 1, 1)), None);
    }
    #[test]
    fn the_raise_to_safe_counts_only_what_safe_would_have_sent() {
        // 20 matched in all, but only 10 that safe would have sent: not enough.
        let f = Figures {
            shadow_matched: 20,
            safe_matched: 10,
            ..Default::default()
        };
        assert_eq!(suggest(Level::Shadow, &f), None);
        // Matches outside the subset do not dilute it either: 15 of 15 that safe would send.
        let f = Figures {
            shadow_matched: 15,
            shadow_differed: 10,
            safe_matched: 15,
            ..Default::default()
        };
        assert_eq!(
            suggest(Level::Shadow, &f),
            Some(Suggestion::Raise(Level::Safe))
        );
    }
    #[test]
    fn a_differed_always_ask_answer_blocks_the_raise() {
        assert_eq!(suggest(Level::Shadow, &figs(40, 0, 1)), None);
    }
    #[test]
    fn any_always_ask_answer_safe_would_have_sent_blocks_the_raise() {
        // Matched or not: `safe` would have sent a reply to an always-ask question.
        let f = Figures {
            safe_always_ask: 1,
            ..figs(40, 0, 0)
        };
        assert_eq!(suggest(Level::Shadow, &f), None);
    }
    #[test]
    fn unreviewed_sends_never_suggest_autopilot() {
        let f = Figures {
            sent: 40,
            unreviewed: 40,
            ..Default::default()
        };
        assert_eq!(suggest(Level::Safe, &f), None);
        let f = Figures {
            sent: 40,
            kept: 14,
            unreviewed: 26,
            ..Default::default()
        };
        assert_eq!(suggest(Level::Safe, &f), None);
    }
    #[test]
    fn a_suggestion_is_news_again_only_when_its_figures_grow() {
        let raise = Suggestion::Raise(Level::Safe);
        let f = figs(15, 0, 0);
        assert!(is_news(None, raise, &f));
        let noted = Noted {
            suggestion: raise,
            basis: basis(raise, &f),
            dismissed: true,
        };
        assert!(!is_news(Some(&noted), raise, &figs(29, 0, 0)));
        assert!(!shown(Some(&noted), raise, &figs(29, 0, 0)));
        assert!(is_news(Some(&noted), raise, &figs(30, 0, 0)));
        assert!(shown(Some(&noted), raise, &figs(30, 0, 0)));
        // A different suggestion is news at once.
        let lower = Suggestion::Lower(Level::Shadow);
        assert!(is_news(Some(&noted), lower, &f));
        // Not dismissed: always shown, though not logged again.
        let said = Noted {
            dismissed: false,
            ..noted
        };
        assert!(shown(Some(&said), raise, &f) && !is_news(Some(&said), raise, &f));
        // A lowering is news again with one more undo or wrong send.
        let bad = Figures {
            undone: 1,
            ..Default::default()
        };
        let noted = Noted {
            suggestion: lower,
            basis: basis(lower, &bad),
            dismissed: true,
        };
        assert!(!shown(Some(&noted), lower, &bad));
        let worse = Figures { wrong: 1, ..bad };
        assert!(shown(Some(&noted), lower, &worse));
    }
    #[test]
    fn safe_suggests_autopilot_after_15_kept_none_undone_or_wrong() {
        let kept = |kept, undone, wrong| Figures {
            sent: 20,
            kept,
            undone,
            wrong,
            ..Default::default()
        };
        assert_eq!(suggest(Level::Safe, &kept(14, 0, 0)), None);
        assert_eq!(
            suggest(Level::Safe, &kept(15, 0, 0)),
            Some(Suggestion::Raise(Level::Autopilot))
        );
        // An undo or a wrong send blocks the raise and suggests going down instead.
        assert_eq!(
            suggest(Level::Safe, &kept(15, 1, 0)),
            Some(Suggestion::Lower(Level::Shadow))
        );
        assert_eq!(
            suggest(Level::Safe, &kept(15, 0, 1)),
            Some(Suggestion::Lower(Level::Shadow))
        );
        // Autopilot never raises.
        assert_eq!(suggest(Level::Autopilot, &kept(40, 0, 0)), None);
    }
    #[test]
    fn an_undo_or_wrong_at_safe_or_above_suggests_one_step_down() {
        assert_eq!(
            suggest(
                Level::Autopilot,
                &Figures {
                    sent: 10,
                    kept: 9,
                    wrong: 1,
                    ..Default::default()
                }
            ),
            Some(Suggestion::Lower(Level::Safe))
        );
        assert_eq!(
            suggest(
                Level::Safe,
                &Figures {
                    sent: 10,
                    kept: 9,
                    undone: 1,
                    ..Default::default()
                }
            ),
            Some(Suggestion::Lower(Level::Shadow))
        );
        // Shadow has nothing to lower to, but an undo or a wrong send in its window still
        // blocks its raise.
        let f = Figures {
            wrong: 1,
            ..figs(20, 0, 0)
        };
        assert_eq!(suggest(Level::Shadow, &f), None);
        let f = Figures {
            undone: 1,
            ..figs(20, 0, 0)
        };
        assert_eq!(suggest(Level::Shadow, &f), None);
    }
    #[test]
    fn watch_and_off_suggest_nothing() {
        let f = Figures {
            sent: 30,
            kept: 30,
            ..figs(30, 0, 0)
        };
        assert_eq!(suggest(Level::Off, &f), None);
        assert_eq!(suggest(Level::Watch, &f), None);
        let bad = Figures {
            undone: 3,
            wrong: 2,
            ..f
        };
        assert_eq!(suggest(Level::Off, &bad), None);
        assert_eq!(suggest(Level::Watch, &bad), None);
    }
}
