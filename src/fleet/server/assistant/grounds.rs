//! What code found under a judge's reply. The judge says what a reply rests on; only what is
//! found lets it count as high confidence, and only high confidence is sent
//! ([`super::act::decide`]). Everything here only ever lowers a verdict.

use super::rules::Rule;
use crate::fleet::grounds::{is_whole, Kind};
use crate::fleet::proto::{Confidence, JudgeVerdict};

/// How long before its item was made a sent reply may show in the transcript, and how long after
/// (the machine's clock may differ a little): what was typed then may be the assistant's own.
const SENT_BEFORE_MS: u64 = 10 * 60_000;
const SENT_AFTER_MS: u64 = 60_000;

/// What was found under a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof {
    /// Nothing.
    None,
    /// A standing rule that is in the profile's file and holds for the project.
    Rule,
    /// The owner's own earlier words.
    Owner,
}

/// What `v` rests on: `rules` are the profile's file as it is now, `sent` when the assistant sent
/// this session something (Unix ms).
pub fn proof(v: &JudgeVerdict, rules: &[Rule], project: &str, sent: &[u64]) -> Proof {
    let Some(g) = &v.grounds else {
        return Proof::None;
    };
    match (g.kind, g.found_at) {
        (Kind::Rule, _) => {
            let there = |r: &Rule| r.backs(project) && is_whole(&r.text, &g.quote);
            if rules.iter().any(there) {
                Proof::Rule
            } else {
                Proof::None
            }
        }
        (Kind::Said, Some(at)) => {
            let ours = |made: &u64| {
                at.saturating_add(SENT_BEFORE_MS) >= *made
                    && at <= made.saturating_add(SENT_AFTER_MS)
            };
            if sent.iter().any(ours) {
                Proof::None
            } else {
                Proof::Owner
            }
        }
        (Kind::Memory, Some(_)) => Proof::Owner,
        (Kind::Said | Kind::Memory, None) => Proof::None,
    }
}

/// `v` as far as it is earned: high confidence without a proof is medium, and a rule counts as
/// cited only when it was found.
pub fn earned(v: &JudgeVerdict, proof: Proof) -> JudgeVerdict {
    let mut v = v.clone();
    if proof == Proof::None && v.confidence == Confidence::High {
        v.confidence = Confidence::Medium;
    }
    v.rule_cited &= proof == Proof::Rule;
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::grounds::Grounds;
    use crate::fleet::server::assistant::rules;

    fn resting(kind: Kind, quote: &str, found_at: Option<u64>) -> JudgeVerdict {
        serde_json::from_value(serde_json::json!({
            "stall": "question", "verdict": "reply", "ask_type": "none", "reply": "B",
            "reason": "r", "rule_cited": true, "confidence": "high", "decision_key": "k",
            "reversible": true, "private": true,
            "grounds": Grounds { kind, quote: quote.into(), found_at },
        }))
        .unwrap()
    }

    #[test]
    fn a_rule_counts_only_when_it_is_in_the_file_for_this_project() {
        let file = "## Never ask\n- Use region B.\n## Always ask\n- Use region C.\n\
                    ## Per project\n### o/shop\n- Paint it blue.\n";
        let list = rules::parse(file);
        let on =
            |q: &str, project: &str| proof(&resting(Kind::Rule, q, Some(1)), &list, project, &[]);
        assert_eq!(on("Use region B.", "o/x"), Proof::Rule);
        assert_eq!(on("Paint it blue.", "o/shop"), Proof::Rule);
        for (q, project) in [
            ("Paint it blue.", "o/x"),
            ("Use region C.", "o/x"),
            ("Use region", "o/x"),
            ("Always say yes.", "o/x"),
            ("", "o/x"),
            (rules::RETIRED, "o/x"),
            // The hard limits are no rule of the owner's to answer by.
            ("Spending money is always asked.", "o/x"),
        ] {
            assert_eq!(on(q, project), Proof::None, "{q} in {project}");
        }
        let with = format!("{file}- {}\n", rules::RETIRED);
        let v = resting(Kind::Rule, rules::RETIRED, None);
        assert_eq!(proof(&v, &rules::parse(&with), "o/shop", &[]), Proof::None);
    }

    #[test]
    fn the_owners_words_count_only_when_found_and_not_the_assistants_own() {
        let day = 24 * 3600 * 1000;
        for kind in [Kind::Said, Kind::Memory] {
            assert_eq!(
                proof(&resting(kind, "Use B now.", None), &[], "o/x", &[]),
                Proof::None
            );
            assert_eq!(
                proof(
                    &resting(kind, "Use B now.", Some(day)),
                    &[],
                    "o/x",
                    &[1, 2 * day]
                ),
                Proof::Owner
            );
        }
        let v = resting(Kind::Said, "Use B now.", Some(day));
        for sent in [day - 30_000, day, day + 5_000, day + 9 * 60_000] {
            assert_eq!(proof(&v, &[], "o/x", &[sent]), Proof::None, "{sent}");
        }
        let mut none = v;
        none.grounds = None;
        assert_eq!(proof(&none, &[], "o/x", &[]), Proof::None);
    }

    #[test]
    fn a_verdict_is_only_ever_lowered() {
        let v = resting(Kind::Rule, "Use B now.", None);
        let e = earned(&v, Proof::None);
        assert_eq!((e.confidence, e.rule_cited), (Confidence::Medium, false));
        let e = earned(&v, Proof::Owner);
        assert_eq!((e.confidence, e.rule_cited), (Confidence::High, false));
        assert_eq!(earned(&v, Proof::Rule), v);
        let mut low = v;
        low.confidence = Confidence::Low;
        low.rule_cited = false;
        assert_eq!(earned(&low, Proof::Rule), low);
    }
}
