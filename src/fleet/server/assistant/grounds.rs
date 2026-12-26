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

/// Whether code found the owner's own words that `v`, as [`earned`], rests on.
pub fn theirs(v: &JudgeVerdict) -> bool {
    (v.grounds.as_ref()).is_some_and(|g| g.kind == Kind::Said && g.found_at.is_some())
}

/// `v` as far as it is earned: high confidence without a proof is medium, and a rule counts as
/// cited, and as what a suggestion rests on, only when it was found. One that was not is a guess
/// there, or the owner's own words where those were found.
pub fn earned(v: &JudgeVerdict, proof: Proof) -> JudgeVerdict {
    let unfound = Unfound::of(v, proof);
    let mut v = v.clone();
    if let Some(g) = v.grounds.as_mut().filter(|_| proof != Proof::Owner) {
        g.found_at = None;
    }
    if proof == Proof::None && v.confidence == Confidence::High {
        v.confidence = Confidence::Medium;
    }
    v.rule_cited &= proof == Proof::Rule;
    if proof != Proof::Rule {
        let real = match proof {
            Proof::Owner => "precedent",
            _ => "guess",
        };
        let bases = v.brief.parts.iter_mut().map(|p| &mut p.basis);
        let picks = v.brief.dialog.iter_mut().map(|q| &mut q.rests);
        for basis in bases.chain(picks).chain([&mut v.brief.recommend_basis]) {
            if is_rule(basis) {
                *basis = Some(real.into());
            }
        }
        let found = v.precedent.as_deref().map(|t| unfound.told(t));
        v.precedent = found.filter(|t| !t.is_empty());
    }
    v
}

/// A rule of the owner's that a verdict leans on and code did not find: what the judge says of it
/// is not told as theirs. Nothing, where it leans on none or it was found.
#[derive(Clone, Debug, Default)]
pub struct Unfound {
    leans: bool,
    /// The sentences of its quote, as [`bare`] words.
    quoted: Vec<String>,
}

impl Unfound {
    /// Of the verdict `v` as the judge wrote it.
    pub fn of(v: &JudgeVerdict, proof: Proof) -> Unfound {
        if proof == Proof::Rule {
            return Unfound::default();
        }
        let rule = v.grounds.as_ref().filter(|g| g.kind == Kind::Rule);
        let bases = v.brief.parts.iter().map(|p| &p.basis);
        let mut bases = bases.chain(v.brief.dialog.iter().map(|q| &q.rests));
        Unfound {
            leans: rule.is_some()
                || v.rule_cited
                || is_rule(&v.brief.recommend_basis)
                || bases.any(is_rule),
            quoted: (rule.into_iter())
                .flat_map(|g| sentences(&g.quote))
                .filter(|s| crate::fleet::grounds::names_something(s))
                .map(bare)
                .collect(),
        }
    }

    /// `text` of the judge's for the owner to read, without the sentences that speak of that rule.
    /// Never for what is decided on.
    pub fn told(&self, text: &str) -> String {
        const CLAIMS: &[&str] = &[" your rule ", " your rules ", " your standing rule "];
        let claims = |s: &&str| {
            let s = bare(s);
            CLAIMS.iter().any(|c| s.contains(c)) || self.quoted.iter().any(|q| s.contains(q))
        };
        let all = sentences(text);
        if !self.leans || !all.iter().any(claims) {
            return text.to_owned();
        }
        let left: Vec<&str> = all.into_iter().filter(|s| !claims(s)).collect();
        left.join(" ")
    }
}

fn is_rule(basis: &Option<String>) -> bool {
    (basis.as_deref()).is_some_and(|b| b.trim().eq_ignore_ascii_case("rule"))
}

/// The words of `text`, lower case, a space around each.
fn bare(text: &str) -> String {
    let words = crate::fleet::guess::words_at(text).into_iter();
    let words: Vec<String> = words.map(|(_, w)| w).collect();
    format!(" {} ", words.join(" "))
}

/// The sentences of `text`, each with its end mark.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        let next = text[end..].chars().next();
        if c == '\n' || (matches!(c, '.' | '!' | '?') && next.is_none_or(char::is_whitespace)) {
            out.push(text[from..end].trim());
            from = end;
        }
    }
    out.push(text[from..].trim());
    out.retain(|s| !s.is_empty());
    out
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
    fn a_rule_nobody_found_is_not_told_as_one() {
        let v = resting(Kind::Rule, "Paint every shed blue. Never ask.", None);
        for (said, kept) in [
            ("Your rule: paint it. It is dry.", "It is dry."),
            ("It is dry. You said: paint every shed blue.", "It is dry."),
            ("Your standing rule covers v1.2 of it.", ""),
            (
                "No rule covers it. It is v1.2.",
                "No rule covers it. It is v1.2.",
            ),
            ("Your ruler is\n  here", "Your ruler is\n  here"),
        ] {
            assert_eq!(Unfound::of(&v, Proof::None).told(said), kept);
            assert_eq!(Unfound::of(&v, Proof::Owner).told(said), kept);
            assert_eq!(Unfound::of(&v, Proof::Rule).told(said), said);
        }
        // One that leans on no rule may name one: what is always asked, say.
        let mut hold = v;
        (hold.grounds, hold.rule_cited) = (None, false);
        let said = "Your rules leave colours to you.";
        assert_eq!(Unfound::of(&hold, Proof::None).told(said), said);
    }

    #[test]
    fn a_verdict_is_only_ever_lowered() {
        let v = resting(Kind::Rule, "Use B now.", None);
        let e = earned(&v, Proof::None);
        assert_eq!((e.confidence, e.rule_cited), (Confidence::Medium, false));
        let e = earned(&v, Proof::Owner);
        assert_eq!((e.confidence, e.rule_cited), (Confidence::High, false));
        // Words that were found, but that something sent: not theirs.
        let sent = resting(Kind::Said, "Use B now.", Some(5));
        assert!(!theirs(&earned(&sent, Proof::None)) && !theirs(&earned(&sent, Proof::Rule)));
        assert!(theirs(&earned(&sent, Proof::Owner)));
        assert_eq!(earned(&v, Proof::Rule), v);
        let mut on_rule = v.clone();
        on_rule.brief.recommend_basis = Some("rule".into());
        for (proof, basis) in [
            (Proof::None, "guess"),
            (Proof::Owner, "precedent"),
            (Proof::Rule, "rule"),
        ] {
            let is = earned(&on_rule, proof).brief.recommend_basis;
            assert_eq!(is.as_deref(), Some(basis));
        }
        let mut low = v;
        low.confidence = Confidence::Low;
        low.rule_cited = false;
        assert_eq!(earned(&low, Proof::Rule), low);
    }
}
