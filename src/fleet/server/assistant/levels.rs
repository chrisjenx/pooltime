//! Which level and care a session runs at, and when the track record suggests changing it.

use serde::Serialize;

use crate::config::{Care, Level, ProfilePolicy};
use crate::fleet::server::assistant::store::{Figures, Setting};

/// Shadow decisions (or kept sends) needed before a raise is suggested.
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
    let level = session
        .and_then(|s| s.level)
        .or_else(|| project.and_then(|p| p.level))
        .unwrap_or(policy.default_level);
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

/// A change of level the track record argues for. Serialized as `{"raise": "safe"}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Suggestion {
    Raise(Level),
    Lower(Level),
}

/// At most one suggestion from the figures of the last 14 days (the caller passes them).
/// Lowering beats raising. The caller drops a raise above the profile's `max_level`.
pub fn suggest(level: Level, f: &Figures) -> Option<Suggestion> {
    match level {
        Level::Off | Level::Watch => None,
        Level::Shadow => {
            let total = f.shadow_matched + f.shadow_differed;
            (total >= MIN_SAMPLE
                && f.shadow_matched * 100 >= MIN_MATCH_PERCENT * total
                && f.differed_always_ask == 0)
                .then_some(Suggestion::Raise(Level::Safe))
        }
        Level::Safe => {
            if f.undone + f.wrong > 0 {
                Some(Suggestion::Lower(Level::Shadow))
            } else {
                (f.kept >= MIN_SAMPLE).then_some(Suggestion::Raise(Level::Autopilot))
            }
        }
        Level::Autopilot => (f.undone + f.wrong > 0).then_some(Suggestion::Lower(Level::Safe)),
    }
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
        // Shadow has nothing to lower to: a wrong send does not stop its own raise.
        let f = Figures {
            wrong: 1,
            ..figs(20, 0, 0)
        };
        assert_eq!(
            suggest(Level::Shadow, &f),
            Some(Suggestion::Raise(Level::Safe))
        );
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
