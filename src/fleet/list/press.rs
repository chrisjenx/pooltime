//! The owner's own step of a request, passed by their press on the list's page: *fine, close it* where
//! nothing else is left, *fine* where more comes after it, and *something is missing*. Who may press is the
//! server's to say ([`crate::fleet::server::routes`]): no tool of an assistant's leads here.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::work::{refuse, Done};
use super::{its_own, left, By, Group, Stage, Whole};

/// How long the assistant isn't told of a press: so long the owner can surely take it back.
pub const GRACE: u64 = 60 * 1000;

/// Where the owner finds what was done, in the assistant's words, and when it said so.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Live {
    pub text: String,
    pub at: u64,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// The owner pressed that a request is fine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fine {
    pub at: u64,
    /// The stages of this request that it passed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passed: Vec<String>,
    /// For a part: the request that was pressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with: Option<u64>,
    /// The digest of what they were shown, to know the same press sent twice.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub shown: String,
    /// When the assistant was told: until then they can take it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told_at: Option<u64>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// The owner said what is missing of a request: a no to these stages of theirs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Missing {
    /// The message with their words.
    pub message: u64,
    pub at: u64,
    #[serde(default)]
    pub stages: Vec<String>,
    #[serde(flatten)]
    pub more: Map<String, Value>,
}

/// What a press on *fine* does, and what the owner has before them with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Press {
    pub title: String,
    /// Nothing else is left: it is closed with that. Else only their step passes.
    pub closes: bool,
    /// The stages that it passes, each with its request.
    pub passes: Vec<(u64, String)>,
    /// When the last step before theirs passed.
    pub since: Option<u64>,
    /// Where they find it, or what a check said of it.
    pub proof: Option<String>,
}

impl Press {
    /// As a view gets it, and sends it back with the press.
    pub fn shown(&self) -> Value {
        let step = |(n, s): &(u64, String)| json!({ "request": format!("R{n}"), "stage": s });
        json!({
            "title": self.title,
            "closes": self.closes,
            "passes": self.passes.iter().map(step).collect::<Vec<_>>(),
            "since": self.since,
            "proof": self.proof,
        })
    }

    /// Whether it is about `stage` of request `n`.
    pub fn passes(&self, n: u64, stage: &str) -> bool {
        self.passes.iter().any(|(m, s)| *m == n && s == stage)
    }
}

fn digest(shown: &Value) -> String {
    crate::release::sha256_hex(shown.to_string().as_bytes())
}

impl Whole {
    /// Request `n` and its open parts.
    pub(super) fn open_family(&self, n: u64) -> Vec<u64> {
        let parts = self.requests.iter();
        let parts = parts.filter(|(_, p)| p.parent == Some(n) && p.closed_at.is_none());
        [n].into_iter().chain(parts.map(|(p, _)| *p)).collect()
    }

    /// The stages that request `n` has yet to pass itself, in their order.
    pub(super) fn left_of(&self, n: u64) -> Vec<&Stage> {
        let (stages, r, parts) = (&self.about.stages, &self.requests[&n], self.parts(n));
        match parts.is_empty() {
            true => left(stages, r, &[]),
            false => its_own(stages, r, &parts),
        }
    }

    /// When the owner last said what is missing for `stage` of request `n`.
    pub(super) fn missing_at(&self, n: u64, stage: &str) -> Option<u64> {
        let missing = self.requests[&n].missing.as_ref();
        let missing = missing.filter(|m| m.stages.iter().any(|s| s == stage));
        missing.map(|m| m.at)
    }

    /// When they last said no to it: by an answer, or by what is missing.
    fn no_at(&self, n: u64, stage: &str) -> Option<u64> {
        let answered = self.turned_down(n, stage).map(|(_, at)| at);
        answered.max(self.missing_at(n, stage))
    }

    /// Whether the owner said no to `stage` of request `n`, and nothing came of it since.
    pub(super) fn still_no(&self, n: u64, stage: &str) -> bool {
        let r = &self.requests[&n];
        let passed = r.passed.values().map(|p| p.at);
        let built = passed.chain(r.live.as_ref().map(|l| l.at)).max();
        self.no_at(n, stage)
            .is_some_and(|at| at >= built.unwrap_or(0))
    }

    /// Since when what was done for request `n` is there, and where the owner finds it: by the last stage
    /// before theirs that passed, of it and its parts. `None`: nothing passed.
    pub fn live(&self, n: u64) -> (Option<u64>, Option<String>) {
        let all = self.requests.iter();
        let its = all.filter(|(m, r)| **m == n || (r.parent == Some(n) && !r.dropped));
        let mut last = Vec::new();
        for (m, r) in its {
            let stages = self.stages_of(*m).into_iter();
            let done = stages.filter(|s| !matches!(s.group, Group::Yours | Group::Waiting));
            last.extend(done.rev().find_map(|s| r.passed.get(&s.name)));
        }
        let last = last.into_iter().max_by_key(|p| p.at);
        let said = self.requests[&n].live.as_ref().map(|l| l.text.clone());
        // What a session says passed a stage is for the assistant, not for them.
        let checked = last.filter(|p| p.by == By::Check).map(|p| p.proof.clone());
        (last.map(|p| p.at), said.or(checked))
    }

    /// What a press on *fine* would do for request `n` now; `None`: nothing of it is the owner's to pass.
    /// A part has none: it goes with what it is a part of.
    pub fn press(&self, n: u64) -> Option<Press> {
        let r = self.requests.get(&n)?;
        if r.closed_at.is_some() || r.parent.is_some() {
            return None;
        }
        let its = self.open_family(n);
        let asked = |m: &u64| self.asked_about(*m).iter().any(|(_, q)| q.open());
        if its.iter().any(asked) {
            return None;
        }
        let yours = |s: &&Stage| s.group == Group::Yours;
        let all: Vec<(u64, Vec<&Stage>)> = its.iter().map(|m| (*m, self.left_of(*m))).collect();
        let only_theirs = all.iter().all(|(_, left)| left.iter().all(yours));
        let closes = only_theirs && all.iter().any(|(_, left)| !left.is_empty());
        let mut passes = Vec::new();
        for (m, left) in all {
            let count = if closes { left.len() } else { 1 };
            let theirs = left.into_iter().take(count).filter(yours);
            for s in theirs {
                match self.still_no(m, &s.name) || self.still_no(n, &s.name) {
                    true if closes => return None,
                    true => continue,
                    false => {}
                }
                // In the middle they have to know where to look.
                if closes || self.requests[&m].live.is_some() {
                    passes.push((m, s.name.clone()));
                }
            }
        }
        if passes.is_empty() {
            return None;
        }
        let at = passes.iter().map(|(m, _)| *m).find(|_| !closes);
        let (since, proof) = self.live(at.unwrap_or(n));
        Some(Press {
            title: r.title.clone(),
            closes,
            passes,
            since,
            proof,
        })
    }

    /// Whether the owner can pass `stage` of request `n` by a press now.
    pub(super) fn is_pressable(&self, n: u64, stage: &str) -> bool {
        let top = self.requests[&n].parent.unwrap_or(n);
        self.press(top).is_some_and(|p| p.passes(n, stage))
    }

    /// The owner pressed *fine* on request `n`, with just `shown` before them. False: it isn't that, or
    /// not any more, and nothing was done.
    pub fn say_fine(&mut self, n: u64, shown: &Value, now: u64) -> bool {
        let digest = digest(shown);
        // Sent again, as its answer got lost.
        let fine = self.requests.get(&n).and_then(|r| r.fine.as_ref());
        if fine.is_some_and(|f| f.with.is_none() && f.shown == digest) {
            return true;
        }
        let Some(press) = self.press(n).filter(|p| p.shown() == *shown) else {
            return false;
        };
        let its = match press.closes {
            true => self.open_family(n),
            false => press.passes.iter().map(|(m, _)| *m).chain([n]).collect(),
        };
        for (m, stage) in &press.passes {
            let proof = "“fine”, pressed on the list's page".to_owned();
            self.mark(*m, stage, By::Owner, proof, None, now);
        }
        for m in its {
            let r = self.requests.get_mut(&m).expect("it is open");
            let its = press.passes.iter().filter(|(p, _)| *p == m);
            r.fine = Some(Fine {
                at: now,
                passed: its.map(|(_, s)| s.clone()).collect(),
                with: (m != n).then_some(n),
                shown: if m == n {
                    digest.clone()
                } else {
                    String::new()
                },
                told_at: None,
                more: Map::new(),
            });
            if press.closes {
                r.closed_at = Some(now);
                r.note = Some(match &press.proof {
                    Some(p) => format!("you said it is fine · {p}"),
                    None => "you said it is fine".into(),
                });
                self.off_with(m, now);
            }
        }
        true
    }

    /// The owner takes back that request `n` is fine: all is as it was before. Only until its assistant was
    /// told ([`Whole::told_fine`]).
    pub fn unsay_fine(&mut self, n: u64) -> Done {
        let Some(at) = (self.requests.get(&n))
            .and_then(|r| r.fine.as_ref())
            .filter(|f| f.with.is_none())
            .map(|f| f.at)
        else {
            return refuse(format!("there is no “fine” on R{n} to take back"));
        };
        if self.told_fine(n) {
            return refuse(format!(
                "the assistant knows already that R{n} is fine: tell it what is missing"
            ));
        }
        for (m, r) in &mut self.requests {
            let its = |f: &Fine| f.at == at && (*m == n || f.with == Some(n));
            let Some(fine) = r.fine.take_if(|f| its(f)) else {
                continue;
            };
            for s in &fine.passed {
                r.passed.remove(s);
            }
            if r.closed_at == Some(at) {
                r.closed_at = None;
                r.note = None;
            }
        }
        Ok(())
    }

    /// Whether the assistant was told that request `n` is fine.
    pub fn told_fine(&self, n: u64) -> bool {
        let fine = self.requests.get(&n).and_then(|r| r.fine.as_ref());
        fine.is_some_and(|f| f.told_at.is_some())
    }

    /// Message `message` of the owner's says what is missing of request `n`: a no to each step that a press
    /// on *fine* would pass. Where there is none (any more), it is a word about it like any other.
    pub fn say_missing(&mut self, n: u64, message: u64, now: u64) {
        let Some(press) = self.press(n) else { return };
        for (m, stage) in press.passes {
            let r = self.requests.get_mut(&m).expect("it is open");
            if !r.turned_down.contains(&stage) {
                r.turned_down.push(stage.clone());
            }
            let new = Missing {
                message,
                at: now,
                stages: Vec::new(),
                more: Map::new(),
            };
            let was = r.missing.take().filter(|x| x.message == message);
            r.missing.insert(was.unwrap_or(new)).stages.push(stage);
        }
    }
}

#[cfg(test)]
mod tests;
