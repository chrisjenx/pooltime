//! What of a list waits for its owner, for everything that counts it: the assistant's row, its page and
//! what tells their phone. Worked out from the list and from which sessions are there, never kept.

use super::levels::{Change, What};
use super::stands::plain;
use super::Whole;
use crate::fleet::proto::{FleetSession, SessionInfo};
use crate::fleet::server::covers;
use crate::fleet::server::push::watch::{needs_input, on_board};
use crate::fleet::view::allow::{at_a_plan, at_a_prompt, only_there};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// It wants an answer.
    Question,
    /// The assistant proposes to work in another way.
    Change,
    /// It does something for good by itself, unless they say no.
    Announced,
    /// A request is at a step of theirs, and more comes after it.
    Step,
    /// Everything but their own step of a request has passed: a press closes it. Nothing stands still
    /// for that.
    Close,
}

/// One thing that waits for the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    /// The same for as long as it is the same thing: `Q7`, `C2`, `prompt:<session>:<id>`,
    /// `dialog:<session>:<id>`, or `session:<session>` where nothing tells one wait from the next. `D4`
    /// for what is announced, `R5` for a request at a step of theirs.
    pub key: String,
    pub kind: Kind,
    /// The request that it is about, for what is on the list itself.
    pub request: Option<u64>,
    /// The session that waits, for what isn't on the list itself.
    pub session: Option<String>,
    /// That session has an amber row of its own in the session list, as it isn't folded away with the
    /// automated ones. The assistant's own has none: that is this list's.
    pub stands_itself: bool,
    /// What it asks, in a line.
    pub text: String,
    /// Since when it waits, where that is known: nothing says it of a dialog or a prompt. Those are last.
    pub at: Option<u64>,
}

/// A session's name without the project's `title` before it (`Shop: cart`).
pub fn short(title: &str, name: &str) -> String {
    let (title, name) = (plain(title), plain(name));
    let rest = name
        .split_once(':')
        .filter(|(p, rest)| p.trim().eq_ignore_ascii_case(&title) && !rest.trim().is_empty());
    rest.map_or(name.clone(), |(_, rest)| rest.trim().to_owned())
}

impl Change {
    /// What it would change, in a line.
    fn in_short(&self) -> String {
        match &self.what {
            What::Level { area, from, to, .. } => {
                let (area, from, to) = (area.name(), from.name(), to.name());
                format!("{area}: “{to}” instead of “{from}”")
            }
            What::Rule { area, text, .. } => format!("{}, a new rule: {text}", area.name()),
            What::Stages { .. } => "other steps for how work gets done".into(),
            What::Check { name, .. } => format!("a script that checks “{name}”"),
        }
    }
}

impl Whole {
    /// Whether `s` is one of the sessions of this list, of `profile` and `project`: of that project, or
    /// on an open request. Not its assistant.
    pub fn has_session(&self, profile: &str, project: &str, s: &SessionInfo) -> bool {
        let here = !project.is_empty() && s.project == project;
        let on = || {
            let open = self.requests.values().filter(|r| r.closed_at.is_none());
            open.flat_map(|r| &r.who).any(|w| s.is(&w.id))
        };
        s.profile.as_deref() == Some(profile) && !self.is_assistant(s) && (here || on())
    }

    fn is_assistant(&self, s: &SessionInfo) -> bool {
        self.about.assistant.as_deref().is_some_and(|a| s.is(a))
    }

    /// What waits for the owner, the oldest first: the questions and proposals of this list of `profile`
    /// and `project`, and what those of `sessions` that belong to it wait for. One whose machine is
    /// offline can't be answered. Not a flag of the assistant's own session.
    pub fn open(&self, profile: &str, project: &str, sessions: &[FleetSession]) -> Vec<Open> {
        let own = |key, kind, text: &str, at| Open {
            key,
            kind,
            request: None,
            session: None,
            stands_itself: false,
            text: plain(text),
            at: Some(at),
        };
        let asked = self.questions.iter().filter(|(_, q)| q.open());
        let asked = asked.map(|(n, q)| Open {
            request: q.request,
            ..own(format!("Q{n}"), Kind::Question, &q.text, q.at)
        });
        let changes = self.changes.iter().filter(|(_, c)| c.open());
        let changes = changes.map(|(n, c)| own(format!("C{n}"), Kind::Change, &c.in_short(), c.at));
        let mut all: Vec<Open> = asked.chain(changes).collect();
        for s in sessions.iter().filter(|s| s.offline_since.is_none()) {
            let assistant = self.is_assistant(&s.info);
            if !assistant && !self.has_session(profile, project, &s.info) {
                continue;
            }
            if let Some(asks) = self.waits_at(s) {
                all.extend(self.waits_of(s, asks, assistant));
            }
        }
        all.sort_by_key(|o| o.at.unwrap_or(u64::MAX));
        all
    }

    /// Whether `s`, a session of this list, waits for the owner, and then whether with a question of its own:
    /// the same as what alerts their phone. What the assistant says beside its questions is about them.
    pub fn waits_at(&self, s: &FleetSession) -> Option<bool> {
        let assistant = self.is_assistant(&s.info);
        let listed = self.questions.values().any(|q| q.open());
        let beside = assistant && listed;
        let for_assistant = covers::for_assistant(&s.info) && (!assistant || listed);
        let asks = needs_input(s) && !for_assistant;
        // The assistant's own flag is its session's, not the list's: it has its own words and push.
        let flag = s.info.needs_you.as_ref().is_some_and(|f| !f.ended) && !assistant;
        (asks || flag || (on_board(s) && !beside)).then_some(asks)
    }

    /// [`Whole::open`], and what else they can press: a no to what is announced, and each request that is at
    /// their own step.
    pub fn all_open(
        &self,
        profile: &str,
        project: &str,
        sessions: &[FleetSession],
        now: u64,
    ) -> Vec<Open> {
        let more = |key, kind, request, text: &str, at| Open {
            key,
            kind,
            request,
            session: None,
            stands_itself: false,
            text: plain(text),
            at,
        };
        let soon = self.decisions.iter().filter(|(_, d)| d.waits(now));
        let soon = soon.map(|(n, d)| {
            let key = format!("D{n}");
            more(key, Kind::Announced, d.request, &d.what, Some(d.at))
        });
        let mut all = self.open(profile, project, sessions);
        all.extend(soon);
        // One that something else is open about stands with that.
        let asked = self.asks_by_request(&all);
        let free = |n: &&u64| !self.open_family(**n).iter().any(|m| asked.contains_key(m));
        let steps = self.requests.keys().filter(free).filter_map(|n| {
            let p = self.press(*n)?;
            let kind = match p.closes {
                true => Kind::Close,
                false => Kind::Step,
            };
            Some(more(format!("R{n}"), kind, Some(*n), &p.title, p.live().0))
        });
        let steps: Vec<Open> = steps.collect();
        all.extend(steps);
        all.sort_by_key(|o| o.at.unwrap_or(u64::MAX));
        all
    }

    /// What `s` waits for: each permission prompt, its dialog, or only that it waits, as with a flag or
    /// questions on its board.
    fn waits_of(&self, s: &FleetSession, asks: bool, assistant: bool) -> Vec<Open> {
        let s = &s.info;
        let id = &s.session_id;
        let prompts = s.prompt_hooks.iter().filter(|_| asks);
        let mut keys: Vec<String> = prompts.map(|p| format!("prompt:{id}:{p}")).collect();
        let dialog = covers::dialog(s).filter(|_| asks && !only_there(s));
        keys.extend(dialog.map(|d| format!("dialog:{id}:{d}")));
        if keys.is_empty() {
            keys.push(format!("session:{id}"));
        }
        let of = |key: String| Open {
            text: self.wants(s, asks, &key),
            key,
            kind: Kind::Question,
            request: None,
            session: Some(id.clone()),
            stands_itself: !assistant && (s.automated.is_none() || s.pinned),
            at: s.needs_you.as_ref().filter(|_| !asks).map(|f| f.since),
        };
        keys.into_iter().map(of).collect()
    }

    /// What `s` wants to know by what `key` says, in a line.
    fn wants(&self, s: &SessionInfo, asks: bool, key: &str) -> String {
        let name = short(&self.about.title, &s.name);
        if asks && !key.starts_with("dialog:") && at_a_prompt(s) {
            return match at_a_plan(s) {
                true => format!("{name} has a plan for you to approve"),
                false => format!("{name} wants your permission"),
            };
        }
        let asked = s.asked.as_ref().map(|a| plain(&a.text));
        let flag = s.needs_you.as_ref().map(|f| plain(&f.what));
        let needs = s.needs.as_deref().filter(|_| asks).map(plain);
        let board = s.board.as_ref().filter(|b| b.live && b.waiting > 0);
        let board = board.and_then(|b| b.asks.as_deref()).map(plain);
        let said = asked.or(flag).or(needs).or(board);
        let said = said.filter(|t| !t.is_empty());
        said.unwrap_or_else(|| format!("{name} waits for you"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::fleet::proto::{Automated, NeedsYou, SessionState};

    fn list() -> Whole {
        let level = |from: &str, to: &str| json!({"kind": "level", "area": "merge", "from": from, "to": to, "today": "a", "then": "b"});
        let who = |id: &str, closed: Value| {
            json!({"title": "x", "words": "x", "asked_at": 1, "closed_at": closed,
                "who": [{"id": id, "name": id}]})
        };
        let asked =
            |text: &str, at: u64| json!({"text": text, "options": [], "kind": "look", "at": at});
        let mut answered = asked("Over?", 1);
        answered["settled_at"] = json!(2);
        let v = json!({
            "about": {"title": "Shop", "assistant": "a", "running": "on"},
            "requests": {"1": who("elsewhere", json!(null)), "2": who("was", json!(5))},
            "questions": {"1": answered, "2": asked("May I close\n#188?", 30), "3": asked("And #190?", 10)},
            "changes": {
                "1": {"what": level("ask", "some"), "at": 20},
                "2": {"what": level("ask", "all"), "at": 5, "settled_at": 6},
            },
        });
        let of = |k: &str| v[k].clone();
        Whole {
            about: serde_json::from_value(of("about")).unwrap(),
            requests: serde_json::from_value(of("requests")).unwrap(),
            questions: serde_json::from_value(of("questions")).unwrap(),
            changes: serde_json::from_value(of("changes")).unwrap(),
            ..Whole::default()
        }
    }

    fn session(id: &str, project: &str) -> FleetSession {
        let info = SessionInfo {
            session_id: id.into(),
            name: format!("Shop: {id}"),
            profile: Some("p".into()),
            project: project.into(),
            state: SessionState::Blocked,
            started_at: Some(40),
            automated: Some(Automated::default()),
            ..SessionInfo::default()
        };
        FleetSession {
            machine: "mini".into(),
            info,
            placement: None,
            offline_since: None,
        }
    }

    fn keys(l: &Whole, sessions: &[FleetSession]) -> Vec<String> {
        let all = l.open("p", "x/shop", sessions);
        all.into_iter().map(|o| o.key).collect()
    }

    #[test]
    fn what_is_open_comes_with_the_oldest_first() {
        let all = list().open("p", "x/shop", &[]);
        let said: Vec<_> = all.iter().map(|o| (&*o.key, o.kind, &*o.text)).collect();
        assert_eq!(
            said,
            [
                ("Q3", Kind::Question, "And #190?"),
                (
                    "C1",
                    Kind::Change,
                    "Merging: “ask about some” instead of “ask me”"
                ),
                ("Q2", Kind::Question, "May I close #188?"),
            ]
        );
    }

    #[test]
    fn what_its_sessions_wait_for_counts_each_once() {
        let mut l = list();
        let mut dialog = session("dialog", "x/shop");
        // By its transcript and by the hook beside it: one.
        dialog.info.dialog = Some("t1".into());
        dialog.info.dialog_hook = Some("t1".into());
        let mut prompts = session("prompts", "x/shop");
        prompts.info.prompt_hooks = vec!["p1".into(), "p2".into()];
        let mut mine = session("mine", "x/shop");
        mine.info.automated = None;
        let mut works = session("works", "x/shop");
        works.info.state = SessionState::Working;
        let mut offline = session("offline", "x/shop");
        offline.offline_since = Some(1);
        let mut other = session("other", "x/shop");
        other.info.profile = Some("q".into());
        let all = [
            dialog,
            prompts,
            mine,
            works,
            offline,
            other,
            session("elsewhere", "x/lib"),
            session("was", "x/lib"),
        ];
        l.questions.clear();
        l.changes.clear();
        assert_eq!(
            keys(&l, &all),
            [
                "dialog:dialog:t1",
                "prompt:prompts:p1",
                "prompt:prompts:p2",
                "session:mine",
                "session:elsewhere",
            ]
        );
        let open = l.open("p", "x/shop", &all);
        let itself: Vec<bool> = open.iter().map(|o| o.stands_itself).collect();
        assert_eq!(itself, [false, false, false, true, false]);
        // Nobody knows since when: not since the session is there.
        assert!(open.iter().all(|o| o.at.is_none()));
        // Pinned, it isn't folded away.
        let mut pinned = session("pinned", "x/shop");
        pinned.info.pinned = true;
        assert!(l.open("p", "x/shop", &[pinned])[0].stands_itself);
        assert_eq!(open[1].text, "prompts wants your permission");
        assert_eq!(open[4].text, "elsewhere waits for you");
    }

    #[test]
    fn a_dialog_of_the_assistants_counts_and_its_flag_does_not() {
        let l = list();
        let mut a = session("a", "x/shop");
        a.info.state = SessionState::Working;
        a.info.automated = None;
        a.info.needs_you = Some(NeedsYou {
            what: "plug the phone in".into(),
            since: 45,
            ..NeedsYou::default()
        });
        let of = |a: &FleetSession| keys(&l, std::slice::from_ref(a));
        assert_eq!(of(&a), ["Q3", "C1", "Q2"]);
        a.info.state = SessionState::Blocked;
        a.info.dialog = Some("t1".into());
        assert_eq!(of(&a), ["Q3", "C1", "Q2", "dialog:a:t1"]);
        let open = l.open("p", "x/shop", &[a]);
        assert!(!open[3].stands_itself);
    }
}
