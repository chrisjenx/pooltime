//! What of a session's waits another session has on its board: a session that looks after others
//! puts their questions on its own list, and the same question must not ask for the owner twice.
//!
//! Only what a board names exactly is covered, only while the board is live and its session is
//! there, and only within one profile. In doubt a wait shows: a permission prompt always does,
//! whatever a board claims.

use std::time::Duration;

use crate::fleet::proto::{
    start_of, Cover, FlagSource, NeedsYou, SessionBoard, SessionInfo, SessionState, SessionStatus,
    With,
};
use crate::fleet::stall::{is_dialog, is_shut_out, speaks_of_approval};

/// How long a new dialog of a session a board looks after may take to get on that board. Until
/// then it doesn't ask for the owner.
pub const GRACE: Duration = Duration::from_secs(3 * 60);

/// What a session waits for an answer to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    /// A question dialog, by the id of its call where that is known.
    Dialog(Option<String>),
    /// A question in its text, by the [`start_of`] its line.
    Text(String),
    /// A permission prompt, or something that can't be told from one.
    Prompt,
}

/// Whether the session waits for an answer: blocked, or working with Claude Code's status
/// `waiting`, and not only by a guess ([`guessed`]). Whoever is to give it.
pub fn asks(s: &SessionInfo) -> bool {
    stands(s) && !guessed(s)
}

/// [`asks`], by Claude Code's word alone.
fn stands(s: &SessionInfo) -> bool {
    s.state == SessionState::Blocked
        || (s.state == SessionState::Working && s.status == Some(SessionStatus::Waiting))
}

/// Whether the session waits only by Claude Code's reading of its text, while it keeps a live board:
/// what it asks its owner is there, so the reading doesn't count. Never with a dialog or a permission
/// prompt, or what can't be told from one.
pub fn guessed(s: &SessionInfo) -> bool {
    s.board.as_ref().is_some_and(|b| b.live) && read_in_text(s)
}

/// Whether nothing but Claude Code's reading of its text says that the session waits. Not where
/// that may be about a sign-in or a limit: a session stopped by one can't tell of it on its board.
pub fn read_in_text(s: &SessionInfo) -> bool {
    !(s.dialogs || s.dialog.is_some() || s.dialog_hook.is_some())
        && !is_shut_out(s.needs.as_deref(), s.detail.as_deref())
        && matches!(kind(s), Some(Wait::Text(_)))
}

/// Whether `s` waits for something that only its owner can settle. A question in its text isn't that for
/// an assistant that looks after it: that one answers it, or asks it itself.
pub fn only_for_owner(s: &SessionInfo) -> bool {
    let asks = asks(s) && s.with.is_none() && !read_in_text(s);
    let board = s.board.as_ref().is_some_and(|b| b.live && b.waiting > 0);
    asks || board || s.needs_you.as_ref().is_some_and(|f| !f.ended)
}

/// Whether the assistant that looks after `s` is to answer what it asks ([`only_for_owner`]).
pub fn for_assistant(s: &SessionInfo) -> bool {
    s.alerts_with.is_some() && asks(s) && read_in_text(s)
}

/// The id of the dialog `s` waits at, by its transcript or by the hook that waits beside it. `None`
/// while another one may be the one it shows: several are open, or the two name different ones (the
/// transcript's may be of an older look).
pub fn dialog(s: &SessionInfo) -> Option<String> {
    match (&s.dialog, &s.dialog_hook) {
        _ if s.dialogs => None,
        (Some(a), Some(b)) if a != b => None,
        (a, b) => a.as_ref().or(b.as_ref()).cloned(),
    }
}

/// What `s` waits for, if it [`asks`].
pub fn wait(s: &SessionInfo) -> Option<Wait> {
    kind(s).filter(|_| !guessed(s))
}

fn kind(s: &SessionInfo) -> Option<Wait> {
    if !stands(s) {
        return None;
    }
    let needs = s.needs.as_deref().unwrap_or_default();
    if s.waiting_for.as_deref().is_some_and(speaks_of_approval) {
        return Some(Wait::Prompt);
    }
    if is_dialog(needs) {
        return Some(Wait::Dialog(dialog(s)));
    }
    // Claude Code's process waits at a prompt; with a question in its text the turn is over.
    let turn_over = s.status != Some(SessionStatus::Waiting);
    let line = start_of(needs);
    if turn_over && !line.is_empty() && !speaks_of_approval(needs) {
        return Some(Wait::Text(line));
    }
    Some(Wait::Prompt)
}

/// A live board and its session.
#[derive(Clone, Copy, Debug)]
pub struct Board<'a> {
    session: &'a SessionInfo,
    board: &'a SessionBoard,
}

impl<'a> Board<'a> {
    /// The board of `session`, if it is live.
    pub fn of(session: &'a SessionInfo) -> Option<Board<'a>> {
        let board = session.board.as_ref().filter(|b| b.live)?;
        Some(Board { session, board })
    }

    /// Whether it may say anything of `s`: another session of its own profile.
    fn may_have(&self, s: &SessionInfo) -> bool {
        self.session.profile.is_some()
            && self.session.profile == s.profile
            && self.session.session_id != s.session_id
    }

    fn covers(&self, s: &SessionInfo, named: impl Fn(&Cover) -> bool) -> bool {
        self.may_have(s) && (self.board.covers.iter()).any(|c| s.is(&c.session) && named(c))
    }

    /// The id of the session that keeps it.
    pub fn keeper(&self) -> &'a str {
        &self.session.session_id
    }

    /// Whether its session looks after `s`.
    pub fn manages(&self, s: &SessionInfo) -> bool {
        self.may_have(s) && self.board.manages.iter().any(|id| s.is(id))
    }

    fn with(&self, pending: bool) -> With {
        let (name, id) = (self.session.name.trim(), &self.session.session_id);
        let name = match name.is_empty() {
            true => id.chars().take(8).collect(),
            false => name.to_owned(),
        };
        With {
            name,
            session: id.clone(),
            pending,
        }
    }
}

/// Who has what `s` waits for, if it is covered. `since`: how long ago its dialog came up, where
/// that was seen.
pub fn question(s: &SessionInfo, boards: &[Board], since: Option<Duration>) -> Option<With> {
    let wait = wait(s)?;
    let has = |b: &&Board| {
        b.covers(s, |c| match &wait {
            Wait::Dialog(id) => id.is_some() && c.dialog == *id,
            Wait::Text(line) => c.needs.as_ref() == Some(line),
            Wait::Prompt => false,
        })
    };
    if let Some(b) = boards.iter().find(has) {
        return Some(b.with(false));
    }
    let new = matches!(wait, Wait::Dialog(_)) && since.is_some_and(|d| d < GRACE);
    let b = boards.iter().find(|b| new && b.manages(s))?;
    Some(b.with(true))
}

/// Who has what the `flag` of `s` asks for, if it is covered: only one that its agent raised.
pub fn flag(s: &SessionInfo, flag: &NeedsYou, boards: &[Board]) -> Option<With> {
    if flag.source != FlagSource::Agent {
        return None;
    }
    // Shortened as the flag was.
    let same = |said: &String| super::needs_you::one_line(said).as_ref() == Some(&flag.what);
    let has = |b: &&Board| b.covers(s, |c| c.flag.as_ref().is_some_and(same));
    boards.iter().find(has).map(|b| b.with(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIALOG: &str = "answer: Which one? (A / B)";

    fn session(id: &str) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            name: format!("name of {id}"),
            profile: Some("default".into()),
            state: SessionState::Working,
            ..Default::default()
        }
    }

    fn at_dialog(id: &str, dialog: Option<&str>) -> SessionInfo {
        SessionInfo {
            state: SessionState::Blocked,
            status: Some(SessionStatus::Waiting),
            waiting_for: Some("input needed".into()),
            needs: Some(DIALOG.into()),
            dialog: dialog.map(str::to_owned),
            ..session(id)
        }
    }

    fn at_text(id: &str, needs: &str) -> SessionInfo {
        SessionInfo {
            state: SessionState::Blocked,
            needs: Some(needs.into()),
            ..session(id)
        }
    }

    fn cover(session: &str) -> Cover {
        Cover {
            session: session.into(),
            ..Default::default()
        }
    }

    fn dialog(session: &str, id: &str) -> Cover {
        Cover {
            dialog: Some(id.into()),
            ..cover(session)
        }
    }

    fn needs(session: &str, line: &str) -> Cover {
        Cover {
            needs: Some(start_of(line)),
            ..cover(session)
        }
    }

    fn lead(covers: Vec<Cover>, manages: &[&str]) -> SessionInfo {
        let board = SessionBoard {
            live: true,
            covers,
            manages: manages.iter().map(|m| (*m).to_owned()).collect(),
            ..Default::default()
        };
        SessionInfo {
            board: Some(board),
            ..session("lead")
        }
    }

    fn with(lead: &SessionInfo, s: &SessionInfo) -> Option<With> {
        let boards: Vec<Board> = Board::of(lead).into_iter().collect();
        question(s, &boards, None)
    }

    #[test]
    fn a_dialog_is_covered_by_its_id_alone() {
        let l = lead(vec![dialog("s1", "d1"), needs("s1", DIALOG)], &[]);
        let on = With {
            name: "name of lead".into(),
            session: "lead".into(),
            pending: false,
        };
        assert_eq!(with(&l, &at_dialog("s1", Some("d1"))), Some(on.clone()));
        // By the hook's word too, which stands beside it.
        let hook = SessionInfo {
            dialog_hook: Some("d1".into()),
            ..at_dialog("s1", None)
        };
        assert_eq!(with(&l, &hook), Some(on.clone()));
        let both = |dialog: Option<&str>, hook: Option<&str>, dialogs| SessionInfo {
            dialog_hook: hook.map(str::to_owned),
            dialogs,
            ..at_dialog("s1", dialog)
        };
        let (d1, d2) = (Some("d1"), Some("d2"));
        assert_eq!(with(&l, &both(d1, d1, false)), Some(on.clone()));
        // Not while another one may be the one it shows: several are open, or the two differ.
        for s in [
            both(None, d1, true),
            both(d1, None, true),
            both(d1, d1, true),
            both(d1, d2, false),
            both(d2, d1, false),
        ] {
            assert_eq!(with(&l, &s), None, "{s:?}");
        }
        // By any id the session goes by.
        let resumed = SessionInfo {
            other_ids: vec!["s1".into()],
            ..at_dialog("first", Some("d1"))
        };
        assert_eq!(with(&l, &resumed), Some(on));
        // The next one, one not known, another session's.
        for s in [
            at_dialog("s1", Some("d2")),
            at_dialog("s1", None),
            at_dialog("s2", Some("d1")),
        ] {
            assert_eq!(with(&l, &s), None, "{s:?}");
        }
    }

    /// Its own live board says what it asks, not Claude Code's reading of its last message.
    #[test]
    fn a_wait_by_its_text_alone_does_not_count_beside_its_live_board() {
        let of = |live, waiting| {
            Some(SessionBoard {
                live,
                waiting,
                ..Default::default()
            })
        };
        let text = at_text("s1", "answer the question in that session");
        for (board, counts) in [
            (None, true),
            (of(false, 0), true),
            (of(true, 0), false),
            (of(true, 1), false),
        ] {
            let s = SessionInfo {
                board,
                ..text.clone()
            };
            assert_eq!((asks(&s), guessed(&s)), (counts, !counts), "{s:?}");
            assert_eq!(wait(&s).is_some(), counts);
        }
        // Stopped by a sign-in or a limit, in Claude Code's words or as it reads them.
        for (needs, detail) in [
            ("Login expired \u{b7} Please run /login", ""),
            ("sign in again on this machine", ""),
            ("wait for the limit to reset, or add credits", ""),
            (
                "answer the question",
                "You've hit your session limit \u{b7} resets 3pm",
            ),
            ("answer the question", "Credit balance is too low"),
        ] {
            let s = SessionInfo {
                board: of(true, 1),
                needs: Some(needs.into()),
                detail: Some(detail.into()),
                ..text.clone()
            };
            assert!(asks(&s) && !guessed(&s), "{needs} / {detail}");
        }
        // A dialog, a hook beside one, a prompt, and what can't be told from one.
        let live = SessionInfo {
            board: of(true, 0),
            ..text
        };
        let needs = |needs: Option<&str>| SessionInfo {
            needs: needs.map(str::to_owned),
            ..live.clone()
        };
        for s in [
            needs(Some(DIALOG)),
            needs(Some("approve Bash: ./deploy.sh")),
            needs(None),
            SessionInfo {
                status: Some(SessionStatus::Waiting),
                ..live.clone()
            },
            SessionInfo {
                dialog_hook: Some("d1".into()),
                ..live.clone()
            },
        ] {
            assert!(asks(&s), "{s:?}");
        }
    }

    #[test]
    fn a_question_in_its_text_is_covered_by_its_line() {
        let long = "word ".repeat(200);
        let l = lead(
            vec![needs("s1", "Which  region\n?"), needs("s2", &long)],
            &[],
        );
        assert!(with(&l, &at_text("s1", "Which region ?")).is_some());
        assert!(with(&l, &at_text("s2", &format!("{long} and more"))).is_some());
        assert_eq!(with(&l, &at_text("s1", "Which zone?")), None);
        assert_eq!(with(&l, &at_text("s1", "")), None);
        // It went on.
        let on = SessionInfo {
            state: SessionState::Working,
            ..at_text("s1", "Which region ?")
        };
        assert_eq!(with(&l, &on), None);
    }

    #[test]
    fn a_permission_prompt_is_never_covered() {
        for line in [
            "approve Bash: rm -r build",
            "Claude needs your permission to use Bash",
            "Allow this command?",
            "run the tests",
        ] {
            let l = lead(
                vec![needs("s1", line), dialog("s1", "d1"), needs("s1", "")],
                &["s1"],
            );
            let prompt = SessionInfo {
                needs: Some(line.into()),
                waiting_for: None,
                ..at_dialog("s1", Some("d1"))
            };
            assert_eq!(wait(&prompt), Some(Wait::Prompt), "{line}");
            let boards = [Board::of(&l).unwrap()];
            assert_eq!(question(&prompt, &boards, Some(Duration::ZERO)), None);
        }
        // Words of approval in its text are left to the owner too, and so is a prompt told of
        // beside an open dialog.
        let l = lead(vec![needs("s1", "May I approve it?")], &[]);
        assert_eq!(with(&l, &at_text("s1", "May I approve it?")), None);
        let l = lead(vec![dialog("s1", "d1")], &[]);
        let both = SessionInfo {
            waiting_for: Some("approval".into()),
            ..at_dialog("s1", Some("d1"))
        };
        assert_eq!(with(&l, &both), None);
        // A dialog that speaks of approval is a dialog.
        let asks = SessionInfo {
            needs: Some("answer: Do you approve the plan? (Yes / No)".into()),
            ..at_dialog("s1", Some("d1"))
        };
        assert!(with(&l, &asks).is_some());
    }

    #[test]
    fn a_board_speaks_only_for_other_sessions_of_its_profile_and_while_live() {
        let s = at_dialog("s1", Some("d1"));
        let l = lead(vec![dialog("s1", "d1"), dialog("lead", "d1")], &[]);
        assert!(with(&l, &s).is_some());
        for profile in [Some("claude-work".to_owned()), None] {
            let other = SessionInfo {
                profile,
                ..s.clone()
            };
            assert_eq!(with(&l, &other), None);
        }
        let own = SessionInfo {
            board: l.board.clone(),
            ..at_dialog("lead", Some("d1"))
        };
        assert_eq!(with(&own, &own), None);
        let mut old = l.clone();
        old.board.as_mut().unwrap().live = false;
        assert_eq!(with(&old, &s), None);
        let unknown = SessionInfo { profile: None, ..l };
        let s = SessionInfo { profile: None, ..s };
        assert_eq!(with(&unknown, &s), None, "older agents say no profile");
    }

    #[test]
    fn a_new_dialog_of_a_managed_session_has_a_while() {
        let l = lead(vec![dialog("s1", "d1")], &["s1", "s2"]);
        let boards = [Board::of(&l).unwrap()];
        let ago = |s: &SessionInfo, d: Option<Duration>| question(s, &boards, d).map(|w| w.pending);
        let (early, late) = (Some(GRACE - Duration::from_secs(1)), Some(GRACE));
        for d in [Some("d2"), None] {
            assert_eq!(ago(&at_dialog("s1", d), early), Some(true));
            assert_eq!(ago(&at_dialog("s1", d), late), None);
            // Nobody saw it come up: it may be old.
            assert_eq!(ago(&at_dialog("s1", d), None), None);
        }
        assert_eq!(ago(&at_dialog("s1", Some("d1")), early), Some(false), "on");
        assert_eq!(ago(&at_dialog("s3", Some("d3")), early), None, "not its");
        assert_eq!(ago(&at_text("s2", "Which one?"), early), None, "no dialog");
    }

    #[test]
    fn a_flag_is_covered_by_its_text_alone() {
        let long = "Plug in your phone and ".repeat(12);
        let raised = |what: &str, source| NeedsYou {
            what: super::super::needs_you::one_line(what).unwrap(),
            source,
            ..Default::default()
        };
        let named = |what: &str| Cover {
            flag: Some(start_of(what)),
            ..cover("s1")
        };
        let l = lead(vec![named("Look at  the mock"), named(&long)], &["s1"]);
        let boards = [Board::of(&l).unwrap()];
        let s = session("s1");
        for what in ["Look at the mock", long.as_str()] {
            let f = raised(what, FlagSource::Agent);
            assert!(flag(&s, &f, &boards).is_some(), "{what}");
            // One of a shell shows, whatever it says.
            assert_eq!(flag(&s, &raised(what, FlagSource::Shell), &boards), None);
        }
        let other = raised("Unlock the phone", FlagSource::Agent);
        assert_eq!(flag(&s, &other, &boards), None);
    }
}
