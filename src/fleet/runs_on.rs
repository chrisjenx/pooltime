//! What a session runs on, in words for its assistant, and when another model or a lower effort pays
//! (docs/fleet.md, "When another model pays"). Another model reads the whole conversation anew, as the
//! prompt cache is each model's own; another effort keeps the cache. What is said here is a hint: nothing
//! is changed by it.

use super::proto::{Activity, ActivityKind, ModelInfo, SessionInfo};

/// How long Claude Code's prompt cache holds, in milliseconds.
const CACHE_HOLDS: u64 = 60 * 60 * 1000;
/// Below this many tokens a change saves cents.
const LONG: u64 = 100_000;
/// A session's end, once its pull request is there, in medians of real ones: how many requests it still
/// makes, and what each adds to the cache and answers, in tokens.
const REQUESTS: f64 = 16.0;
const ADDS: f64 = 2_200.0;
const ANSWERS: f64 = 520.0;
/// How long the conversation of a new session is once it has begun, in tokens, and on average for a small
/// job.
const BEGINS: f64 = 32_000.0;
const SMALL: f64 = 45_000.0;

/// Dollars for a token: read from the cache, written to it for an hour, answered.
#[derive(Clone, Copy)]
struct Price {
    read: f64,
    write: f64,
    answer: f64,
}

const SONNET: Price = per_million(0.10, 4.0, 10.0);

const fn per_million(read: f64, write: f64, answer: f64) -> Price {
    Price {
        read: read / 1e6,
        write: write / 1e6,
        answer: answer / 1e6,
    }
}

impl Price {
    /// Of `model`, an id or an alias, with a conversation of `tokens`. By its family, whose prices stay the
    /// same over most versions. `None`: not known here.
    fn of(model: &str, tokens: u64) -> Option<Price> {
        let has = |family| model.split(['-', '[']).any(|w| w == family);
        // The one version with quite another price.
        if model.contains("haiku-4") {
            return None;
        }
        Some(match () {
            _ if has("fable") => per_million(0.20, 16.0, 40.0),
            _ if has("opus") => per_million(0.20, 8.0, 20.0),
            _ if has("sonnet") => SONNET,
            _ if has("haiku") && tokens > LONG => per_million(0.05, 1.0, 2.5),
            _ if has("haiku") => per_million(0.01, 0.2, 0.5),
            _ => return None,
        })
    }

    /// Of one more request in a conversation of `tokens`.
    fn request(self, tokens: f64) -> f64 {
        tokens * self.read + ADDS * self.write + ANSWERS * self.answer
    }
}

/// After how many more requests it has paid that a session with `tokens` in the cache of `from` goes on with
/// `to`. `None`: never, or not known.
pub fn pays_after(from: &str, to: &str, tokens: u64) -> Option<u64> {
    let (from, to) = (Price::of(from, tokens)?, Price::of(to, tokens)?);
    let tokens = tokens as f64;
    let saves = from.request(tokens) - to.request(tokens);
    (saves > 0.0).then(|| (tokens * (to.write - to.read) / saves).ceil() as u64)
}

/// Whether so many more requests are more than a session at its end still makes.
pub fn is_many(requests: u64) -> bool {
    requests as f64 > REQUESTS
}

/// Whether `i` has made no request for so long that its conversation is in no cache any more.
pub fn slept(i: &SessionInfo, now: u64) -> bool {
    let quiet = |a: &Activity| a.since.filter(|_| a.kind != ActivityKind::Active);
    let last = match &i.activity {
        Some(a) => quiet(a),
        None => i.finished_at,
    };
    last.is_some_and(|at| now.saturating_sub(at) >= CACHE_HOLDS)
}

/// The model and effort that the next request goes out on.
fn next(m: &ModelInfo) -> (Option<&str>, Option<&str>) {
    let tuned = m.tuned.as_ref().filter(|t| t.failed.is_none());
    let model = tuned.and_then(|t| t.model.as_ref()).or(m.model.as_ref());
    let effort = tuned.and_then(|t| t.effort.as_ref()).or(m.effort.as_ref());
    (model.map(String::as_str), effort.map(String::as_str))
}

/// `opus-5-6, medium, 279k tokens`; empty where nothing is known.
pub fn words(m: &ModelInfo) -> String {
    let (model, effort) = next(m);
    let model = model.map(|m| m.trim_start_matches("claude-").to_owned());
    let tokens = m.context_tokens.map(thousands);
    let all = [model, effort.map(str::to_owned), tokens];
    all.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// `279k tokens`.
pub fn thousands(tokens: u64) -> String {
    format!("{}k tokens", tokens.div_ceil(1000))
}

/// Whether the owner picked a model or an effort for it, and that stands or is about to.
pub fn is_picked(m: &ModelInfo) -> bool {
    m.picked.is_some() || m.pending.as_ref().is_some_and(|p| p.error.is_none())
}

/// What an assistant could do about what a session runs on.
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub words: &'static str,
    /// About how much it saves, in dollars: to tell which matters most.
    pub saves: f64,
}

/// What could be done about `i`, with a turn running or not. That it is the assistant's to change is for
/// the caller to know.
pub fn hint(i: &SessionInfo, in_turn: bool, now: u64) -> Option<Hint> {
    let m = i.model_info.as_ref()?;
    let (model, effort) = next(m);
    let (model, tokens) = (model?, m.context_tokens?);
    let is_large = ["opus", "fable"].iter().any(|f| model.contains(f));
    if in_turn || is_picked(m) || m.tuned.is_some() || !is_large || tokens < LONG {
        return None;
    }
    let price = Price::of(model, tokens)?;
    let all = tokens as f64;
    if slept(i, now) {
        return Some(Hint {
            words: "slept over an hour: a smaller model costs nothing extra now",
            saves: all * (price.write - SONNET.write),
        });
    }
    let open = |state: &str| matches!(state, "open" | "draft");
    let waits = i
        .prs
        .iter()
        .any(|p| open(&p.state) && p.checks_failed == 0 && p.checks_passed + p.checks_pending > 0);
    let fails = (i.prs.iter()).any(|p| open(&p.state) && p.checks_failed > 0);
    (waits && !fails).then(|| Hint {
        words: match effort {
            Some("low") => "little left? Hand it to a small new session: another model here reads all of it anew",
            _ => "little left? Hand it to a small new session or lower its effort: another model here reads all of it anew",
        },
        saves: REQUESTS * (price.request(all) - SONNET.request(SMALL)) - BEGINS * SONNET.write,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{PendingModel, PrInfo, Tuned};

    const NOW: u64 = 1_800_000_000_000;
    const MINUTE: u64 = 60_000;

    /// It did nothing for `quiet` minutes, and has a pull request whose checks are green.
    fn session(model: &str, tokens: u64, quiet: u64) -> SessionInfo {
        SessionInfo {
            activity: Some(Activity {
                kind: ActivityKind::Background,
                since: Some(NOW - quiet * MINUTE),
                ..Activity::default()
            }),
            prs: vec![PrInfo {
                state: "open".into(),
                checks_passed: 3,
                ..PrInfo::default()
            }],
            model_info: Some(ModelInfo {
                model: Some(model.into()),
                effort: Some("medium".into()),
                context_tokens: Some(tokens),
                ..ModelInfo::default()
            }),
            ..SessionInfo::default()
        }
    }

    fn says(i: &SessionInfo) -> &'static str {
        hint(i, false, NOW).map_or("", |h| h.words)
    }

    #[test]
    fn another_model_pays_late_in_a_long_conversation_unless_it_is_tiny() {
        let after = |from, to| pays_after(from, to, 279_000);
        assert_eq!(after("claude-opus-5-6", "sonnet"), Some(26));
        assert_eq!(after("claude-opus-5-6[1m]", "claude-haiku-5-5"), Some(4));
        assert!(after("claude-fable-5-2", "opus").unwrap() > 40);
        assert!(is_many(26) && !is_many(4));
        // No cheaper, or not known.
        assert_eq!(after("claude-sonnet-5-6", "opus"), None);
        assert_eq!(after("claude-opus-5-5", "claude-opus-5-6"), None);
        assert_eq!(after("gpt-x", "sonnet"), None);
        assert_eq!(after("claude-opus-5-6", "claude-haiku-4-5"), None);
    }

    #[test]
    fn after_an_hour_without_a_request_the_cache_is_gone() {
        assert!(!slept(&session("claude-opus-5-6", 1, 59), NOW));
        assert!(slept(&session("claude-opus-5-6", 1, 60), NOW));
        let mut i = session("claude-opus-5-6", 1, 60);
        i.activity.as_mut().unwrap().kind = ActivityKind::Active;
        assert!(!slept(&i, NOW));
        i.activity = None;
        assert!(
            !slept(&i, NOW),
            "it may be at a dialog, in the middle of a turn"
        );
        i.finished_at = Some(NOW - 60 * MINUTE);
        assert!(slept(&i, NOW));
    }

    #[test]
    fn it_says_what_the_next_request_goes_out_on() {
        let mut m = session("claude-opus-5-6", 278_100, 0).model_info.unwrap();
        assert_eq!(words(&m), "opus-5-6, medium, 279k tokens");
        m.tuned = Some(Tuned {
            effort: Some("low".into()),
            ..Tuned::default()
        });
        assert_eq!(words(&m), "opus-5-6, low, 279k tokens");
        m.tuned.as_mut().unwrap().model = Some("sonnet".into());
        assert_eq!(words(&m), "sonnet, low, 279k tokens");
        m.tuned.as_mut().unwrap().failed = Some(1);
        assert_eq!(words(&m), "opus-5-6, medium, 279k tokens");
        assert_eq!(words(&ModelInfo::default()), "");
    }

    #[test]
    fn a_hint_comes_after_a_long_sleep_or_while_checks_run() {
        let long = says(&session("claude-opus-5-6", 279_000, 61));
        assert!(long.starts_with("slept over an hour"), "{long}");
        let mut i = session("claude-opus-5-6", 279_000, 5);
        assert!(says(&i).contains("or lower its effort"), "{}", says(&i));
        i.model_info.as_mut().unwrap().effort = Some("low".into());
        assert!(says(&i).starts_with("little left?"), "{}", says(&i));
        assert!(!says(&i).contains("effort"), "{}", says(&i));
        assert_eq!(hint(&i, true, NOW), None);
        for (passed, pending, failed, state, there) in [
            (0, 2, 0, "draft", true),
            (3, 0, 1, "open", false),
            (0, 0, 0, "open", false),
            (3, 0, 0, "merged", false),
        ] {
            let p = &mut i.prs[0];
            (p.checks_passed, p.checks_pending, p.checks_failed) = (passed, pending, failed);
            p.state = state.into();
            assert_eq!(
                !says(&i).is_empty(),
                there,
                "{state} {passed} {pending} {failed}"
            );
        }
    }

    #[test]
    fn no_hint_for_a_pick_a_tuned_a_small_or_another_kind_of_model() {
        for model in ["claude-sonnet-5-6", "claude-haiku-5-5", "gpt-x"] {
            assert_eq!(says(&session(model, 279_000, 90)), "", "{model}");
        }
        assert_eq!(says(&session("claude-opus-5-6", 99_000, 90)), "");
        let with = |change: fn(&mut ModelInfo)| {
            let mut i = session("claude-opus-5-6", 279_000, 90);
            change(i.model_info.as_mut().unwrap());
            (says(&i), is_picked(i.model_info.as_ref().unwrap()))
        };
        assert_eq!(with(|m| m.picked = Some(1)), ("", true));
        assert_eq!(
            with(|m| m.pending = Some(PendingModel::default())),
            ("", true)
        );
        assert_eq!(with(|m| m.tuned = Some(Tuned::default())), ("", false));
        // One that failed changed nothing.
        let failed = with(|m| {
            m.pending = Some(PendingModel {
                error: Some("x".into()),
                ..PendingModel::default()
            })
        });
        assert!(!failed.0.is_empty() && !failed.1);
    }

    #[test]
    fn the_longer_conversation_saves_more() {
        let saves = |tokens, quiet| hint(&session("claude-opus-5-6", tokens, quiet), false, NOW);
        for quiet in [5, 90] {
            let (a, b) = (
                saves(150_000, quiet).unwrap(),
                saves(400_000, quiet).unwrap(),
            );
            assert!(0.0 < a.saves && a.saves < b.saves, "{a:?} {b:?}");
        }
    }
}
