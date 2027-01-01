//! Where an open request stands for its owner, and what happens with it, in a line: the same words in
//! every view. Worked out from the list and from which sessions are there, never kept.

use serde_json::{json, Value};

use super::{Group, Request, Whole};

/// Where a request stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// It should move, and nothing moves it.
    Still,
    /// A stage of the project's.
    Stage(String),
    /// No stage says where it is.
    InWork,
    /// Everything passed.
    Closing,
    Waits,
    NotStarted,
    Done,
    /// The assistant came across it by itself, and nobody is on it.
    Found,
}

impl Place {
    /// Whether it is counted as in work.
    pub fn in_work(&self) -> bool {
        use Place::*;
        matches!(self, Still | Stage(_) | InWork | Closing)
    }

    /// How a view gets it. One that doesn't know a name goes by the request's `stage`.
    fn id(&self) -> &'static str {
        match self {
            Place::Still => "still",
            Place::Stage(_) => "stage",
            Place::InWork => "in_work",
            Place::Closing => "closing",
            Place::Waits => "waits",
            Place::NotStarted => "not_started",
            Place::Done => "done",
            Place::Found => "found",
        }
    }
}

/// `text` on one line, without control characters.
pub(super) fn plain(text: &str) -> String {
    let shown = text.replace(char::is_control, " ");
    shown.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Request {
    /// Since when it stands as it does.
    pub fn stands_since(&self) -> u64 {
        self.closed_at.or(self.line_at).unwrap_or(self.asked_at)
    }
}

impl Whole {
    /// Where request `n` stands. `alive`: a session is there and hasn't ended; `waits`: it waits for
    /// its owner, where they can do something about it.
    pub fn place(
        &self,
        n: u64,
        now: u64,
        alive: impl Fn(&str) -> bool,
        waits: impl Fn(&str) -> bool,
    ) -> Place {
        let r = &self.requests[&n];
        if r.closed_at.is_some() {
            return Place::Done;
        }
        let parts: Vec<(u64, &Request)> = (self.requests.iter())
            .filter(|(_, p)| p.parent == Some(n) && p.closed_at.is_none())
            .map(|(p, r)| (*p, r))
            .collect();
        let its: Vec<u64> = parts.iter().map(|(p, _)| *p).chain([n]).collect();
        let asked = |n: &u64| self.asked_about(*n).iter().any(|(_, q)| q.open());
        let mut who = parts.iter().flat_map(|(_, p)| &p.who).chain(&r.who);
        if its.iter().any(asked) || who.any(|w| waits(&w.id)) {
            return Place::Waits;
        }
        let stage = self.stage(n);
        let begun = |r: &Request| r.begun_at.is_some() || !r.who.is_empty() || !r.passed.is_empty();
        let begun = begun(r) || self.parts(n).iter().any(|p| begun(p));
        let waiting = match stage {
            Some(s) => s.group == Group::Waiting,
            None => self.about.stages.is_empty() && !begun,
        };
        if waiting {
            return match r.own {
                Some(_) => Place::Found,
                None => Place::NotStarted,
            };
        }
        if stage.is_none() && !self.about.stages.is_empty() {
            return Place::Closing;
        }
        let due = |n: &u64| self.due(*n, now, &alive).is_some();
        // Somebody on it, or on a part of it, moves all of it.
        let moves = its
            .iter()
            .any(|m| self.requests[m].who.iter().any(|w| alive(&w.id)));
        let still = !moves && its.iter().any(due);
        match stage {
            _ if still => Place::Still,
            Some(s) => Place::Stage(s.name.clone()),
            None => Place::InWork,
        }
    }

    /// What happens with request `n`, in a line: what its assistant says, or what is known without it.
    pub fn says(&self, n: u64, place: &Place, alive: impl Fn(&str) -> bool) -> String {
        let r = &self.requests[&n];
        let said = plain(&r.line);
        let next = r.next.as_ref().map(|n| plain(&n.what));
        let parts = self.parts(n);
        let done = parts.iter().filter(|p| p.closed_at.is_some()).count();
        let counted = (!parts.is_empty()).then(|| format!("{done} of {} parts done", parts.len()));
        match place {
            Place::Done => {
                let note = r.note.as_deref().map(plain).unwrap_or_default();
                match r.dropped {
                    true => format!("dropped: {note}"),
                    false => note,
                }
            }
            Place::NotStarted | Place::Found => next
                .or_else(|| Some(said).filter(|s| !s.is_empty()))
                .or_else(|| r.own.as_deref().map(plain))
                .unwrap_or_default(),
            Place::Still => {
                let ended = !r.who.is_empty() && !r.who.iter().any(|w| alive(&w.id));
                let what = next.or_else(|| Some(said).filter(|s| !s.is_empty()));
                match (ended, what) {
                    (true, Some(w)) => format!("its session ended · {w}"),
                    (true, None) => "its session ended".into(),
                    (false, Some(w)) => w,
                    (false, None) => "nobody is on it".into(),
                }
            }
            _ if !said.is_empty() => said,
            _ => next.or(counted).unwrap_or_else(|| match r.who.first() {
                Some(_) => "started".into(),
                None => String::new(),
            }),
        }
    }

    /// Both for a view that doesn't work it out itself: `{at, line, since}`, with the `stage` by its
    /// name where it stands at one.
    pub fn stands(
        &self,
        n: u64,
        now: u64,
        alive: impl Fn(&str) -> bool,
        waits: impl Fn(&str) -> bool,
    ) -> Value {
        let place = self.place(n, now, &alive, waits);
        let mut v = json!({
            "at": place.id(),
            "line": self.says(n, &place, alive),
            "since": self.requests[&n].stands_since(),
        });
        if let Place::Stage(name) = &place {
            v["stage"] = json!(name);
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list with stages, and requests that each stand somewhere else.
    fn list() -> Whole {
        let stages = json!([
            {"name": "not started", "group": "waiting"},
            {"name": "building", "group": "moving"},
            {"name": "live", "group": "done"},
        ]);
        let request = |v: Value| {
            let mut r = json!({"title": "t", "words": "w", "asked_at": 5});
            r.as_object_mut()
                .unwrap()
                .extend(v.as_object().unwrap().clone());
            serde_json::from_value::<Request>(r).unwrap()
        };
        let passed = json!({"by": "session", "proof": "p", "at": 6});
        let begun = json!({"not started": passed});
        let on = json!([{"id": "s1", "name": "cart"}]);
        let gone = json!([{"id": "s2", "name": "old"}]);
        let asks = json!([{"id": "s3", "name": "asks"}]);
        let all = [
            json!({}),
            json!({"own": "came across it"}),
            json!({"passed": begun, "who": on, "line": "tests\nare running", "line_at": 9}),
            json!({"passed": begun, "who": gone}),
            json!({"passed": begun, "who": asks}),
            json!({"closed_at": 20, "note": "it is out"}),
            json!({"passed": {"not started": passed, "building": passed, "live": passed}}),
            json!({"closed_at": 20, "dropped": true, "note": "too dear"}),
        ];
        let mut l = Whole::default();
        l.about.stages = serde_json::from_value(stages).unwrap();
        l.requests = (1..).zip(all.map(request)).collect();
        l
    }

    #[test]
    fn each_request_stands_somewhere_and_says_what_happens() {
        let l = list();
        let alive = |id: &str| id == "s1" || id == "s3";
        let at = |n| l.stands(n, 1 << 40, alive, |id| id == "s3");
        let want = [
            (1, "not_started", "", 5),
            (2, "found", "came across it", 5),
            (3, "stage", "tests are running", 9),
            (4, "still", "its session ended", 5),
            (5, "waits", "started", 5),
            (6, "done", "it is out", 20),
            (7, "closing", "", 5),
            (8, "done", "dropped: too dear", 20),
        ];
        for (n, place, line, since) in want {
            let v = at(n);
            assert_eq!(
                (&v["at"], &v["line"], &v["since"]),
                (&json!(place), &json!(line), &json!(since)),
                "R{n}"
            );
        }
        assert_eq!(at(3)["stage"], "building");
        assert_eq!(at(4).get("stage"), None);
    }
}
