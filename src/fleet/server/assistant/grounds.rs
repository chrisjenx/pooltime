//! What code found under a judge's reply. The judge says what a reply rests on; only what is
//! found lets it count as high confidence, and only high confidence is sent
//! ([`super::act::decide`]). Everything here only ever lowers a verdict.

use super::rules::Rule;
use crate::fleet::grounds::{is_whole, Kind};
use crate::fleet::proto::{Confidence, JudgeVerdict};

/// What was found under a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof {
    /// Nothing.
    None,
    /// A standing rule that is in the profile's file and holds for the project.
    Rule,
    /// The owner's own last words.
    Owner,
}

/// What `v` rests on: `rules` are the profile's file as it is now, `typed` whether the message its
/// quote is in was really typed there, not delivered by pooltime
/// ([`super::store::AssistantStore::was_typed`]).
pub fn proof(v: &JudgeVerdict, rules: &[Rule], project: &str, typed: bool) -> Proof {
    let Some(g) = &v.grounds else {
        return Proof::None;
    };
    let there = |r: &Rule| r.backs(project) && is_whole(&r.text, &g.quote);
    match g.kind {
        Kind::Rule if rules.iter().any(there) => Proof::Rule,
        Kind::Said if g.found_at.is_some() && typed => Proof::Owner,
        Kind::Rule | Kind::Said | Kind::Memory => Proof::None,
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
            "grounds": Grounds { kind, quote: quote.into(), found_at, lines: vec![] },
        }))
        .unwrap()
    }

    #[test]
    fn a_rule_counts_only_when_it_is_in_the_file_for_this_project() {
        let file = "## Never ask\n- Use region B.\n## Always ask\n- Use region C.\n\
                    ## Per project\n### O/Shop\n- Paint it blue.\n";
        let list = rules::parse(file);
        let on =
            |q: &str, project: &str| proof(&resting(Kind::Rule, q, Some(1)), &list, project, true);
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
        assert_eq!(proof(&v, &rules::parse(&with), "o/shop", true), Proof::None);
    }

    #[test]
    fn the_owners_words_count_only_when_found_and_typed_and_memory_never() {
        for (kind, found, typed, want) in [
            (Kind::Said, Some(5), true, Proof::Owner),
            (Kind::Said, Some(5), false, Proof::None),
            (Kind::Said, None, true, Proof::None),
            (Kind::Memory, Some(5), true, Proof::None),
        ] {
            let v = resting(kind, "Use B now.", found);
            assert_eq!(proof(&v, &[], "o/x", typed), want, "{kind:?}");
        }
        let mut none = resting(Kind::Said, "Use B now.", Some(5));
        none.grounds = None;
        assert_eq!(proof(&none, &[], "o/x", true), Proof::None);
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
