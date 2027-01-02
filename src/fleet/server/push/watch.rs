//! Which snapshot changes deserve a push, and how often a device may get one.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use super::remind::Wait;
use super::says;
use crate::config::PushEvent;
use crate::fleet::claude::unwritten::is_stand_in;
use crate::fleet::proto::{
    ActivityKind, FlagSource, FleetSession, NeedsYou, SessionInfo, SessionState, Snapshot,
};
use crate::fleet::server::covers;

/// A session that has just started needing its owner (a question or a flag), or just finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    pub session_id: String,
    /// What the session is called (its name, else project, else the start of its id).
    pub name: String,
    pub event: PushEvent,
    /// The session's profile label ("Work"), else its profile id; `None` from an old agent.
    pub profile_label: Option<String>,
    /// The flag it tells of ([`crate::fleet::proto::NeedsYou::what`]).
    pub what: Option<String>,
    /// It tells of a question: not of a flag alone.
    pub asks: bool,
    /// What it asks, or came to, in its own words ([`says`]).
    pub says: Option<String>,
    /// It finished because it failed.
    pub failed: bool,
}

/// A session that has vanished (its machine went offline, say) is remembered this long, so it
/// coming back unchanged is no news.
pub(crate) const FORGET_AFTER: Duration = Duration::from_secs(3600);

/// A flag its agent raised this shortly before or after the first question came on its board is the
/// same news: one push tells of both.
const SAME_NEWS: Duration = Duration::from_secs(2 * 60);

/// A board that is stale or gone for less than this still waits, as far as a phone shows: it is
/// being written, its session moved, or its machine just woke.
pub const BOARD_AWAY: Duration = Duration::from_secs(5 * 60);

/// Waiting for an answer from its owner: blocked, or working with Claude Code's status `waiting`
/// ([`covers::asks`]), and no other session has the question on its board
/// ([`SessionInfo::with`]). Mirrors the phone app's `WaitingWatcher` (which looks at `blocked`).
///
/// [`SessionInfo::with`]: crate::fleet::proto::SessionInfo::with
pub fn needs_input(s: &FleetSession) -> bool {
    covers::asks(&s.info) && s.info.with.is_none()
}

/// Whether questions for its owner are open on its own live board.
pub fn on_board(s: &FleetSession) -> bool {
    (s.info.board.as_ref()).is_some_and(|b| b.live && b.waiting > 0)
}

/// Waiting for an answer from its owner, on whichever way: to a question of its own, or to those on
/// its board, whatever it does meanwhile.
pub fn waits(s: &FleetSession) -> bool {
    needs_input(s) || on_board(s)
}

/// Whether another session has the question it waits on: that may come back to the owner.
pub fn covered(s: &FleetSession) -> bool {
    covers::asks(&s.info) && s.info.with.is_some()
}

/// Waiting for its owner: for an answer, or with a flag up ([`SessionInfo::needs_you`]), which it
/// may have while it works.
///
/// [`SessionInfo::needs_you`]: crate::fleet::proto::SessionInfo::needs_you
pub fn needs_owner(s: &FleetSession) -> bool {
    waits(s) || s.info.needs_you.is_some()
}

/// Whether the session has nothing else to do until its owner does what its flag says. A shell's
/// flag says so itself, and so does the agent's while all that runs is one shell; with that, the
/// session may also just have come to rest.
pub fn flag_blocks(s: &SessionInfo) -> bool {
    let Some(flag) = &s.needs_you else {
        return false;
    };
    if flag.blocked || flag.source == FlagSource::Shell {
        return flag.blocked;
    }
    match s.activity.as_ref().map(|a| a.kind) {
        Some(ActivityKind::Idle | ActivityKind::Scheduled) => true,
        Some(ActivityKind::Active | ActivityKind::Background | ActivityKind::Stalled) => false,
        Some(ActivityKind::Unknown) | None => {
            covers::guessed(s)
                || matches!(
                    s.state,
                    SessionState::Done | SessionState::Stopped | SessionState::Failed
                )
        }
    }
}

/// Working, or its turn ended while work it started (subagents, shells, MCP tasks) still runs:
/// "finished" waits for that work too.
pub(crate) fn busy(s: &FleetSession) -> bool {
    info_busy(&s.info)
}

/// [`busy`], of what is reported of a session.
pub(crate) fn info_busy(s: &SessionInfo) -> bool {
    s.state == SessionState::Working
        || (s.state == SessionState::Done
            && s.activity
                .as_ref()
                .is_some_and(|a| a.kind == ActivityKind::Background))
}

/// Done for now with a wake-up pending: each cron cycle would otherwise push "finished".
fn wakes_again(s: &FleetSession) -> bool {
    s.info
        .activity
        .as_ref()
        .is_some_and(|a| a.kind == ActivityKind::Scheduled)
}

/// Whether `a` and `b` are one flag, as far as the owner cares: they ask for the same thing. The
/// agent's own flag keeps its start until it is settled, so another start means it was raised
/// again.
fn same_flag(a: &NeedsYou, b: &NeedsYou) -> bool {
    let shell = a.source == FlagSource::Shell || b.source == FlagSource::Shell;
    a.what == b.what && (shell || a.since == b.since)
}

/// A flag a session has up.
#[derive(Clone)]
struct Known {
    flag: NeedsYou,
    /// When it came up, where that was seen.
    up: Option<Instant>,
    /// The owner was told of it: a push with it reached a device ([`Detector::told`], also before
    /// this server started), or it needs none (on an automated session). Kept per flag, not per
    /// device: a device that missed a shell's flag before the agent's covered it hears of it only
    /// by a reminder.
    told: bool,
    /// It was given out as news since it came up, or since its shell was started again.
    given: bool,
}

/// What a session waits on, to tell one question from the next.
#[derive(Clone)]
struct Question {
    dialog: Option<String>,
    needs: Option<String>,
}

impl Question {
    fn of(s: &SessionInfo) -> Option<Question> {
        (covers::asks(s) || covers::guessed(s)).then(|| Question {
            dialog: covers::dialog(s),
            needs: s.needs.clone(),
        })
    }

    fn is(&self, other: &Question) -> bool {
        match (&self.dialog, &other.dialog) {
            (Some(a), Some(b)) if is_stand_in(a) == is_stand_in(b) => a == b,
            // It shows a little after the dialog came up, and may be another one once its call is
            // written.
            _ => self.needs == other.needs,
        }
    }
}

/// The questions open on a session's board: one wait, however many join. Kept while the board is
/// away (stale or gone), only to know them again when it is back.
#[derive(Clone)]
struct Asked {
    open: u32,
    /// The board they are on ([`crate::fleet::proto::SessionBoard::version`]).
    version: String,
    live: bool,
    /// Since when the board is away, where that was seen.
    away: Option<Instant>,
    /// What their reminders count from, and whether they were there when first seen.
    since: Instant,
    baseline: bool,
    /// When the first one came, where that was seen, until a flag shared the push for it
    /// ([`SAME_NEWS`]).
    first: Option<Instant>,
    /// A reminder went out since then.
    reminded: bool,
    /// A push told the owner of them, or they need none.
    told: bool,
}

impl Asked {
    fn just_away(&self, now: Instant) -> bool {
        (self.away).is_some_and(|at| now.saturating_duration_since(at) < BOARD_AWAY)
    }

    /// Whether the board is this one still, as far as its owner was told.
    fn is_known(&self, version: &str, now: Instant) -> bool {
        self.live || self.told && (self.just_away(now) || self.version == version)
    }
}

#[derive(Clone)]
struct Seen {
    /// With a question of its own, or with those on its board.
    waiting: bool,
    /// It waits with a question of its own ([`needs_input`]).
    own: bool,
    /// It waits only by a guess beside its live board ([`covers::guessed`]).
    guessed: bool,
    board: Option<Asked>,
    /// The question it waits on, whoever has that, and whether a push told the owner of it
    /// ([`Detector::told_question`]): one that comes back from another session's board is no news
    /// then.
    question: Option<(Question, bool)>,
    /// While it waits with a question of its own (or by a guess the owner knows): since when, and
    /// whether it was already waiting when first seen.
    since: Instant,
    baseline: bool,
    busy: bool,
    /// Whether the turn running (or last run) was started by another session: latched when the
    /// session goes busy and kept while it stays busy or waits for input, so a peer message
    /// landing mid-turn does not change whose turn it is.
    peer_turn: bool,
    /// Another session answered for it: it was tagged automated.
    automated: bool,
    /// An assistant's alert spoke for it ([`SessionInfo::alerts_with`]).
    assisted: bool,
    /// The flag it shows, last, after a shell's that the agent's own covers: that one shows again
    /// once the agent's is settled. Empty without a flag.
    flags: Vec<Known>,
    /// When the flag it shows first blocked it, and whether it already did when first seen. Kept
    /// while that flag stands, though the session may work now and then: a poll that is started
    /// over is one wait.
    blocks: Option<(Instant, bool)>,
    at: Instant,
}

/// Turns the stream of snapshots into transitions. What the server knows is not persisted, so each
/// machine's first report (after the server starts, or after the machine was gone for
/// [`FORGET_AFTER`]) only sets that machine's baseline: restarting or upgrading the server, or a
/// machine coming back, never announces sessions that were already waiting or finished. Which
/// flags the owner was told of is kept, though: one they were not told of is news then too.
#[derive(Default)]
pub struct Detector {
    known: HashMap<String, Seen>,
    /// Machines whose reports have been seen, and when last.
    machines: HashMap<String, Instant>,
    /// The waits of the last snapshot to remind of.
    waits: Vec<(Wait, Transition)>,
    /// [`Detector::late_flags`].
    late_flags: Vec<Transition>,
    /// [`Detector::told_by_flag`].
    told_by_flag: Vec<String>,
    /// [`Detector::boards_away`].
    boards_away: Vec<String>,
}

impl Detector {
    pub fn next(&mut self, snap: &Snapshot, now: Instant) -> Vec<Transition> {
        let present: Vec<&str> = snap
            .machines
            .iter()
            .filter(|m| m.online)
            .map(|m| m.name.as_str())
            .chain(snap.sessions.iter().map(|s| s.machine.as_str()))
            .collect();
        let mut out = Vec::new();
        self.waits.clear();
        self.late_flags.clear();
        self.told_by_flag.clear();
        self.boards_away.clear();
        for s in &snap.sessions {
            let known_machine = self.machines.contains_key(&s.machine);
            let mut before = self.known.get(&s.info.session_id).cloned();
            // Its assistant was to answer it until now, so what it waits for is news: but for what a push
            // told of already, as its tag also comes and goes with the boards that have its question.
            // So is what it waits for since its assistant no longer looks after it: but for a question in its
            // text, which that was told of, unless it was paused or stopped before it could answer.
            let own_now =
                before.as_ref().is_some_and(|b| b.assisted) && s.info.alerts_with.is_none();
            if let Some(b) = before.as_mut().filter(|b| {
                let theirs = (b.automated || own_now) && s.info.own_again;
                theirs || (own_now && !covers::read_in_text(&s.info))
            }) {
                (b.waiting, b.own, b.blocks) = (false, false, None);
                b.board = b.board.take().filter(|a| a.told);
                b.flags.clear();
            }
            let before = before.as_ref();
            let had = before.and_then(|b| b.board.as_ref());
            let on_board = on_board(s);
            let version = s.info.board.as_ref().map_or("", |b| &b.version);
            let had_board = had.is_some_and(|b| b.is_known(version, now));
            let board_first = on_board && !had_board;
            let own = needs_input(s);
            let guessed = covers::guessed(&s.info);
            let waiting = own || on_board;
            let waited = before.is_some_and(|b| b.waiting);
            let question = Question::of(&s.info);
            // The owner was told of this very question, before another session had it or its own board
            // was live. A guess speaks of what is on the board, so the push for that told of it.
            let by_board = before
                .is_some_and(|b| b.guessed && b.board.as_ref().is_some_and(|a| a.live && a.told));
            let told = before
                .and_then(|b| b.question.as_ref())
                .zip(question.as_ref())
                .is_some_and(|((was, told), now)| (*told || by_board) && was.is(now))
                // Stopped by a sign-in or a limit since, which may leave the words as they were.
                && !(before.is_some_and(|b| b.guessed) && own && !covers::read_in_text(&s.info));
            let own_new = own && !before.is_some_and(|b| b.own) && !told;
            // A wait goes on from where it started; one already going in a machine's first
            // report started when, nobody knows. A question of its own is another one than those on
            // its board. A guess the owner was told of stays one while its board comes and goes.
            let (since, baseline) = match before {
                Some(b) if b.own && own => (b.since, b.baseline),
                // One wait with the questions on that board.
                Some(Seen { board: Some(a), .. }) if told && by_board && own => {
                    (a.since, a.baseline)
                }
                Some(b) if told && (b.own || b.guessed) && (own || guessed) => {
                    (b.since, b.baseline)
                }
                _ => (now, own && !known_machine),
            };
            let busy = busy(s);
            // A turn runs on through a wait for input: the origin stays the one it started with.
            let peer_turn = match before {
                Some(b) if (b.busy || b.own) && (busy || own) => b.peer_turn,
                _ => s.info.turn_origin.as_deref() == Some("peer"),
            };
            let mut flags = Vec::new();
            // Another flag than it showed before.
            let mut other_flag = false;
            // It shows a flag the owner was not told of, and did not show it before.
            let mut news = false;
            if let Some(f) = &s.info.needs_you {
                flags = before.map(|b| b.flags.clone()).unwrap_or_default();
                let mut k = match flags.iter().position(|k| same_flag(&k.flag, f)) {
                    Some(i) => {
                        // Back from behind the agent's.
                        other_flag = i + 1 < flags.len();
                        flags.truncate(i + 1);
                        let k = flags.remove(i);
                        Known {
                            given: k.given && !other_flag,
                            ..k
                        }
                    }
                    None => {
                        other_flag = true;
                        flags.retain(|k| {
                            k.flag.source == FlagSource::Shell && f.source != FlagSource::Shell
                        });
                        Known {
                            flag: f.clone(),
                            up: known_machine.then_some(now),
                            told: false,
                            given: false,
                        }
                    }
                };
                if s.info.automated.is_some() {
                    flags.iter_mut().for_each(|k| k.told = true);
                }
                k.told |= f.told || s.info.automated.is_some();
                // With an ended shell there is nothing to do for the owner any more, unless it is
                // started again.
                let early = f.not_before.is_some_and(|t| now < t);
                news = !k.told && !k.given && !f.ended && !early;
                k.given = (k.given || news) && !f.ended;
                flags.push(k);
            }
            // One that had to wait came up while its session worked: the question's push said
            // nothing of it.
            let had_to_wait = (s.info.needs_you.as_ref()).is_some_and(|f| f.not_before.is_some());
            let recent = |at: Option<Instant>| {
                at.is_some_and(|at| now.saturating_duration_since(at) <= SAME_NEWS)
            };
            let agents = flags.last().filter(|k| k.flag.source == FlagSource::Agent);
            // Its agent's flag just told the owner to look: that push was for the board too.
            let flag_told = board_first && agents.is_some_and(|k| k.told && recent(k.up));
            // The other way round.
            let board_told = on_board
                && had_board
                && agents.is_some()
                && !had_to_wait
                && recent(had.and_then(|b| b.first));
            // A guess that counts no more, as its board is live again, was not answered.
            let stopped_asking = before.is_some_and(|b| b.own) && !own && !guessed;
            let board = match &s.info.board {
                Some(b) if b.waiting == 0 => None,
                Some(b) if on_board => {
                    let old = had.filter(|_| had_board).cloned();
                    let mut a = old.unwrap_or_else(|| Asked {
                        open: b.waiting,
                        version: b.version.clone(),
                        live: true,
                        away: None,
                        since: now,
                        baseline: !known_machine,
                        first: known_machine.then_some(now),
                        reminded: false,
                        told: !known_machine,
                    });
                    // More to answer, or something else, or the owner just answered another
                    // question of it: that may bring new reminders, but never puts off the next one.
                    let more = b.waiting > a.open || b.version != a.version;
                    if a.reminded && (more || stopped_asking) {
                        (a.since, a.reminded) = (now, false);
                    }
                    a.baseline &= !more;
                    (a.open, a.version, a.live, a.away) =
                        (b.waiting, b.version.clone(), true, None);
                    a.told |= flag_told;
                    a.first = a.first.filter(|_| !news && !flag_told);
                    Some(a)
                }
                b => {
                    // First seen stale, by a server that just started: known like any other wait.
                    let stale = b.as_ref().filter(|_| !known_machine).map(|b| Asked {
                        open: b.waiting,
                        version: b.version.clone(),
                        live: false,
                        away: None,
                        since: now,
                        baseline: true,
                        first: None,
                        reminded: false,
                        told: true,
                    });
                    had.cloned().or(stale).map(|a| Asked {
                        live: false,
                        away: if a.live { Some(now) } else { a.away },
                        ..a
                    })
                }
            };
            // What to remind of: its own question before those on its board.
            let wait = match &board {
                Some(b) if !own && on_board => Some((b.since, b.baseline)),
                _ => own.then_some((since, baseline)),
            };
            let board_away = (board.as_ref()).is_some_and(|b| b.told && b.just_away(now));
            // Counted afresh for another flag, and after a question: its own reminders ran
            // meanwhile, and the flag's would all be overdue at once.
            let blocks_now = flag_blocks(&s.info);
            let blocks = before
                .and_then(|b| b.blocks)
                .filter(|_| s.info.needs_you.is_some() && !other_flag && !(waited && !waiting))
                .or_else(|| blocks_now.then_some((now, !known_machine && !news)));
            let seen = Seen {
                waiting,
                own,
                guessed,
                board,
                question: question.map(|q| (q, told)),
                since,
                baseline,
                busy,
                peer_turn,
                automated: s.info.automated.is_some(),
                assisted: s.info.alerts_with.is_some(),
                flags,
                blocks,
                at: now,
            };
            self.known.insert(s.info.session_id.clone(), seen);
            // Followed all the same, so untagging one that waits is no news.
            if s.info.automated.is_some() {
                continue;
            }
            let finished = matches!(s.info.state, SessionState::Done | SessionState::Failed)
                && !busy
                && before.is_some_and(|b| b.busy)
                && !wakes_again(s)
                // It would take the place of the push for its board.
                && !on_board
                // It would take the place of the flag's push on the phone.
                && s.info.needs_you.as_ref().is_none_or(|f| f.ended)
                // Sessions chatting would buzz the phone each exchange; only a turn a peer
                // started stays quiet.
                && !before.is_some_and(|b| b.peer_turn);
            // The assistant's alert tells of all it waits for. Only the assistant itself says that it is done.
            if let Some(with) = &s.info.alerts_with {
                if known_machine && finished && with.session == s.info.session_id {
                    out.push(transition(s, PushEvent::Finished));
                }
                continue;
            }
            if board_away {
                self.boards_away.push(s.info.session_id.clone());
            }
            if let Some((since, baseline)) = wait {
                self.waits.push((
                    Wait {
                        session_id: s.info.session_id.clone(),
                        since,
                        baseline,
                        paused: false,
                    },
                    transition(s, PushEvent::Reminder),
                ));
            }
            if let Some((since, baseline)) = blocks {
                self.waits.push((
                    Wait {
                        session_id: s.info.session_id.clone(),
                        since,
                        baseline,
                        paused: !blocks_now,
                    },
                    flag_transition(s, PushEvent::Reminder),
                ));
            }
            if !known_machine {
                if news {
                    out.push(flag_transition(s, PushEvent::NeedsInput));
                }
                continue;
            }
            if flag_told {
                self.told_by_flag.push(s.info.session_id.clone());
            }
            let asks = own_new || board_first && !flag_told;
            let own_told = own && before.is_some_and(|b| b.own) && !had_to_wait;
            if news && !asks && (own_told || board_told) {
                self.late_flags
                    .push(flag_transition(s, PushEvent::NeedsInput));
            } else if news {
                out.push(Transition {
                    asks,
                    ..flag_transition(s, PushEvent::NeedsInput)
                });
            } else if asks {
                out.push(transition(s, PushEvent::NeedsInput));
            } else if finished {
                out.push(transition(s, PushEvent::Finished));
            }
        }
        for m in present {
            self.machines.insert(m.to_owned(), now);
        }
        self.known
            .retain(|_, s| now.duration_since(s.at) < FORGET_AFTER);
        self.machines
            .retain(|_, at| now.duration_since(*at) < FORGET_AFTER);
        out
    }
}

impl Detector {
    /// What the sessions of the last snapshot need their owner for, each with its reminder
    /// transition: a question, and a flag that blocks, or did ([`Wait::paused`]). A session with
    /// both has the question's first.
    pub fn waits(&self) -> &[(Wait, Transition)] {
        &self.waits
    }

    /// The owner was told of the flag `what` of session `session`, or needs no telling.
    pub fn told(&mut self, session: &str, what: &str) {
        if let Some(seen) = self.known.get_mut(session) {
            for k in seen.flags.iter_mut().filter(|k| k.flag.what == what) {
                k.told = true;
            }
        }
    }

    /// A push told the owner that session `session` asks them something. Counts for the question
    /// it asked them in the last snapshot: in doubt it is told of once more.
    pub fn told_question(&mut self, session: &str) {
        let Some(seen) = self.known.get_mut(session) else {
            return;
        };
        if let Some((_, told)) = seen.question.as_mut().filter(|_| seen.own) {
            *told = true;
        }
        if let Some(b) = seen.board.as_mut().filter(|b| b.live) {
            b.told = true;
        }
    }

    /// A reminder told the owner that session `session` waits.
    pub fn reminded(&mut self, session: &str) {
        self.told_question(session);
        let board = self.known.get_mut(session).and_then(|s| s.board.as_mut());
        if let Some(b) = board {
            b.reminded = true;
        }
    }

    /// The flags that came up since the snapshot before on sessions that were waiting for input
    /// already (one with only its board waiting: since just before). One gets no push of its own if
    /// the owner was told of that wait.
    pub fn late_flags(&self) -> &[Transition] {
        &self.late_flags
    }

    /// The sessions whose board is away, but for less than [`BOARD_AWAY`]: what a phone shows of it
    /// stays, as no push follows when it comes back.
    pub fn boards_away(&self) -> &[String] {
        &self.boards_away
    }

    /// The sessions with a first question on their board in the last snapshot that gets no push of
    /// its own, as their flag's just told the owner.
    pub fn told_by_flag(&self) -> &[String] {
        &self.told_by_flag
    }
}

fn transition(s: &FleetSession, event: PushEvent) -> Transition {
    Transition {
        session_id: s.info.session_id.clone(),
        name: display_name(s),
        event,
        profile_label: profile_label_of(s),
        what: None,
        asks: event == PushEvent::NeedsInput,
        says: words(s, event),
        failed: s.info.state == SessionState::Failed,
    }
}

/// What session `s` says for itself in a push of `event`.
fn words(s: &FleetSession, event: PushEvent) -> Option<String> {
    match event {
        PushEvent::Finished => says::result(s),
        PushEvent::NeedsInput | PushEvent::Reminder | PushEvent::Held => says::ask(s),
    }
}

impl Transition {
    /// Say what the session says by now: this may have been held for a while.
    pub fn look(&mut self, snap: &Snapshot) {
        let mut all = snap.sessions.iter();
        if let Some(s) = all.find(|s| s.info.session_id == self.session_id) {
            self.says = words(s, self.event);
        }
    }

    /// Whether it tells the owner that the session asks them something, whatever else it says.
    pub fn tells_of_question(&self) -> bool {
        let reminds = self.event == PushEvent::Reminder && self.what.is_none();
        self.asks || reminds
    }

    /// Whether it tells of a flag and nothing else.
    pub fn flag_alone(&self) -> bool {
        self.what.is_some() && !self.asks
    }
}

/// [`transition`] telling of the session's flag, and of no question.
fn flag_transition(s: &FleetSession, event: PushEvent) -> Transition {
    Transition {
        what: s.info.needs_you.as_ref().map(|f| f.what.clone()),
        asks: false,
        ..transition(s, event)
    }
}

/// The session's profile label ("Work"), else its profile id; `None` from an old agent.
pub(crate) fn profile_label_of(s: &FleetSession) -> Option<String> {
    s.info
        .profile_label
        .clone()
        .filter(|l| !l.trim().is_empty())
        .or_else(|| s.info.profile.clone())
}

/// What a push calls the session: its name, else project, else the start of its id.
pub(crate) fn display_name(s: &FleetSession) -> String {
    [&s.info.name, &s.info.project]
        .into_iter()
        .map(|n| n.trim())
        .find(|n| !n.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| s.info.session_id.chars().take(8).collect())
}

/// At most this many pushes per device in [`GLOBAL_WINDOW`].
pub const GLOBAL_CAP: usize = 20;
pub const GLOBAL_WINDOW: Duration = Duration::from_secs(600);

/// The wait after a flag's push that failed ([`Limiter::flag_failed`]): the first, at least, and
/// the longest it doubles to.
const RETRY_MIN: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(900);

/// Per device: one push per session and event each `min_interval`, and at most [`GLOBAL_CAP`] in
/// any [`GLOBAL_WINDOW`]. Questions, flags and news each wait out their interval.
pub struct Limiter {
    min_interval: Duration,
    last: HashMap<(String, String, PushEvent), Instant>,
    /// The last push that told a device of a session's flag.
    flags: HashMap<(String, String), Instant>,
    /// The last push that told a device of a session's news.
    news: HashMap<(String, String), Instant>,
    /// (device, session) whose question's or flag's push failed: when it may be tried again,
    /// and the wait that made.
    retries: HashMap<(String, String), (Instant, Duration)>,
    recent: HashMap<String, VecDeque<Instant>>,
}

impl Limiter {
    pub fn new(min_interval: Duration) -> Limiter {
        Limiter {
            min_interval,
            last: HashMap::new(),
            flags: HashMap::new(),
            news: HashMap::new(),
            retries: HashMap::new(),
            recent: HashMap::new(),
        }
    }

    /// Whether `device` may get a push about `session`'s `event` now; counts it when so.
    pub fn allow(&mut self, device: &str, session: &str, event: PushEvent, now: Instant) -> bool {
        let key = (device.to_owned(), session.to_owned(), event);
        if self
            .last
            .get(&key)
            .is_some_and(|t| now.duration_since(*t) < self.min_interval)
        {
            return false;
        }
        let recent = self.recent.entry(device.to_owned()).or_default();
        while recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= GLOBAL_WINDOW)
        {
            recent.pop_front();
        }
        if recent.len() >= GLOBAL_CAP {
            return false;
        }
        recent.push_back(now);
        self.last.insert(key, now);
        self.prune(now);
        true
    }

    /// Whether `device` was told of a question of `session` less than `min_interval` ago: a held
    /// one waits until that has passed.
    pub fn question_waits(&self, device: &str, session: &str, now: Instant) -> bool {
        let key = (device.to_owned(), session.to_owned(), PushEvent::NeedsInput);
        self.last
            .get(&key)
            .is_some_and(|t| now.saturating_duration_since(*t) < self.min_interval)
    }

    /// `device` was told of a question of `session`.
    pub fn question_sent(&mut self, device: &str, session: &str, now: Instant) {
        let key = (device.to_owned(), session.to_owned(), PushEvent::NeedsInput);
        self.last.insert(key, now);
        self.prune(now);
    }

    /// Whether `device` was told of a flag of `session` less than `min_interval` ago: the next
    /// one waits until that has passed.
    pub fn flag_waits(&self, device: &str, session: &str, now: Instant) -> bool {
        self.flags
            .get(&(device.to_owned(), session.to_owned()))
            .is_some_and(|t| now.saturating_duration_since(*t) < self.min_interval)
    }

    /// `device` was told of a flag of `session`.
    pub fn flag_sent(&mut self, device: &str, session: &str, now: Instant) {
        let keep = self.min_interval;
        self.flags
            .retain(|_, t| now.saturating_duration_since(*t) < keep);
        self.flags
            .insert((device.to_owned(), session.to_owned()), now);
    }

    /// [`Limiter::flag_waits`] for news.
    pub fn news_waits(&self, device: &str, session: &str, now: Instant) -> bool {
        self.news
            .get(&(device.to_owned(), session.to_owned()))
            .is_some_and(|t| now.saturating_duration_since(*t) < self.min_interval)
    }

    /// `device` was told of news of `session`.
    pub fn news_sent(&mut self, device: &str, session: &str, now: Instant) {
        let keep = self.min_interval;
        self.news
            .retain(|_, t| now.saturating_duration_since(*t) < keep);
        self.news
            .insert((device.to_owned(), session.to_owned()), now);
    }

    /// Whether a push of `session`'s question or flag failed to reach `device` too short ago
    /// to try again.
    pub fn retry_waits(&self, device: &str, session: &str, now: Instant) -> bool {
        self.retries
            .get(&(device.to_owned(), session.to_owned()))
            .is_some_and(|(at, _)| now < *at)
    }

    /// A push of `session`'s question or flag failed to reach `device`: the wait until the next
    /// try doubles with each failure, until some push reaches the device ([`Limiter::reached`]).
    pub fn flag_failed(&mut self, device: &str, session: &str, now: Instant) {
        // Flags not tried again for long were settled.
        self.retries
            .retain(|_, (at, wait)| now.saturating_duration_since(*at) < *wait);
        let first = self.min_interval.max(RETRY_MIN);
        let key = (device.to_owned(), session.to_owned());
        let wait = self
            .retries
            .get(&key)
            .map_or(first, |(_, w)| (*w * 2).min(RETRY_MAX.max(first)));
        self.retries.insert(key, (now + wait, wait));
    }

    /// The next push of `session`'s flag need not wait: a question goes with it now.
    pub fn retry_now(&mut self, session: &str) {
        self.retries.retain(|k, _| k.1 != session);
    }

    /// A push reached `device`.
    pub fn reached(&mut self, device: &str) {
        self.retries.retain(|k, _| k.0 != device);
    }

    /// The push to `device` just allowed failed: it does not count toward the cap.
    pub fn give_back(&mut self, device: &str) {
        if let Some(q) = self.recent.get_mut(device) {
            q.pop_back();
        }
    }

    fn prune(&mut self, now: Instant) {
        if self.last.len() > 4096 {
            let keep = self.min_interval;
            self.last.retain(|_, t| now.duration_since(*t) < keep);
        }
        self.recent.retain(|_, q| {
            q.back()
                .is_some_and(|t| now.duration_since(*t) < GLOBAL_WINDOW)
        });
    }

    /// Whether a catch-up push (one held while the owner was at a view) may go to `device` now,
    /// counted if so: only the global cap applies, not the per-session interval (it may repeat an
    /// event sent shortly before the owner came back, and it must not be lost to that).
    pub fn allow_catch_up(&mut self, device: &str, now: Instant) -> bool {
        let recent = self.recent.entry(device.to_owned()).or_default();
        while recent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= GLOBAL_WINDOW)
        {
            recent.pop_front();
        }
        if recent.len() >= GLOBAL_CAP {
            return false;
        }
        recent.push_back(now);
        self.prune(now);
        true
    }

    /// Whether `device` has had [`GLOBAL_CAP`] pushes in the last [`GLOBAL_WINDOW`]; counts
    /// nothing (reminders look, so they never use up the budget of new pushes).
    pub fn full(&self, device: &str, now: Instant) -> bool {
        self.recent.get(device).is_some_and(|q| {
            q.iter()
                .filter(|t| now.duration_since(**t) < GLOBAL_WINDOW)
                .count()
                >= GLOBAL_CAP
        })
    }

    /// Forget a device (its token was dropped).
    pub fn forget(&mut self, device: &str) {
        self.recent.remove(device);
        self.last.retain(|k, _| k.0 != device);
        self.flags.retain(|k, _| k.0 != device);
        self.news.retain(|k, _| k.0 != device);
        self.retries.retain(|k, _| k.0 != device);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{SessionInfo, SessionStatus, With};

    fn sess(id: &str, state: SessionState) -> FleetSession {
        FleetSession {
            machine: "mini-1".into(),
            info: SessionInfo {
                session_id: id.into(),
                name: format!("name-{id}"),
                state,
                ..SessionInfo::default()
            },
            offline_since: None,
            placement: None,
        }
    }

    fn snap(sessions: Vec<FleetSession>) -> Snapshot {
        Snapshot {
            machines: vec![],
            sessions,
            ..Default::default()
        }
    }

    fn events(t: &[Transition]) -> Vec<(&str, PushEvent)> {
        t.iter().map(|t| (t.session_id.as_str(), t.event)).collect()
    }

    #[test]
    fn the_first_snapshot_is_only_a_baseline() {
        let mut d = Detector::default();
        let now = Instant::now();
        let s = snap(vec![
            sess("a", SessionState::Blocked),
            sess("b", SessionState::Done),
        ]);
        assert!(d.next(&s, now).is_empty());
        assert!(d.next(&s, now).is_empty(), "unchanged is no news");
    }

    #[test]
    fn blocking_and_finishing_are_announced_once() {
        let mut d = Detector::default();
        let now = Instant::now();
        d.next(
            &snap(vec![
                sess("a", SessionState::Working),
                sess("b", SessionState::Working),
                sess("c", SessionState::Working),
                sess("d", SessionState::Blocked),
            ]),
            now,
        );
        let mut waiting = sess("c", SessionState::Working);
        waiting.info.status = Some(SessionStatus::Waiting);
        let next = snap(vec![
            sess("a", SessionState::Blocked),
            sess("b", SessionState::Done),
            waiting,
            sess("d", SessionState::Failed),
            sess("e", SessionState::Blocked),
            sess("f", SessionState::Done),
        ]);
        let t = d.next(&next, now);
        assert_eq!(
            events(&t),
            [
                ("a", PushEvent::NeedsInput),
                ("b", PushEvent::Finished),
                ("c", PushEvent::NeedsInput),
                ("e", PushEvent::NeedsInput),
            ],
            "blocked->failed and new-and-done are not 'finished'"
        );
        assert_eq!(t[0].name, "name-a");
        assert!(d.next(&next, now).is_empty());
    }

    /// `a`, asking `needs`, which another session has on its board or not.
    fn asking(needs: &str, covered: bool) -> Snapshot {
        let mut s = sess("a", SessionState::Blocked);
        s.info.needs = Some(needs.into());
        s.info.with = covered.then(With::default);
        snap(vec![s])
    }

    #[test]
    fn a_covered_question_neither_pushes_nor_reminds_until_it_comes_back() {
        let mut d = Detector::default();
        let now = Instant::now();
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        // It has another one from the start, or in its while: the owner heard nothing yet. Nor do
        // they while the push that says so doesn't reach them.
        for _ in 0..2 {
            assert!(d.next(&asking("answer: One?", true), now).is_empty());
            assert!(d.waits().is_empty());
            d.told_question("a");
            let back = d.next(&asking("answer: One?", false), now);
            assert_eq!(events(&back), [("a", PushEvent::NeedsInput)]);
            assert_eq!(d.waits().len(), 1);
        }
        d.told_question("a");
        // They did now: however often it goes there and comes back.
        for covered in [true, false, false, true, false] {
            assert!(d.next(&asking("answer: One?", covered), now).is_empty());
            assert_eq!(d.waits().len(), usize::from(!covered), "reminders go on");
        }
        // Another question is news, though the session never went on in between.
        assert!(d.next(&asking("answer: Two?", true), now).is_empty());
        assert_eq!(d.next(&asking("answer: Two?", false), now).len(), 1);
        d.told_question("a");
        // So is the same one asked again.
        d.next(&asking("answer: Two?", true), now);
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        d.next(&asking("answer: Two?", true), now);
        assert_eq!(d.next(&asking("answer: Two?", false), now).len(), 1);
    }

    /// Session "a" with this state, what Claude Code says it needs, and its board: whether that is
    /// live, and its open questions.
    fn with_board(state: SessionState, needs: &str, live: bool, waiting: u32) -> FleetSession {
        let mut s = sess("a", state);
        s.info.needs = Some(needs.into());
        s.info.board = Some(crate::fleet::proto::SessionBoard {
            live,
            waiting,
            ..Default::default()
        });
        s
    }

    const GUESS: &str = "answer the question in that session";
    const PLUG: &str = "Plug in your iPhone";

    /// A detector that has seen `s`, and that this pushed nothing.
    fn seen(s: FleetSession, now: Instant) -> Detector {
        let mut d = Detector::default();
        assert!(d.next(&snap(vec![s]), now).is_empty());
        d
    }

    #[test]
    fn a_guessed_wait_beside_its_live_board_never_pushes() {
        let now = Instant::now();
        let blocked =
            |needs, live, waiting| with_board(SessionState::Blocked, needs, live, waiting);
        let after = |waiting, s: FleetSession| {
            let mut d = seen(with_board(SessionState::Working, "", true, waiting), now);
            d.next(&snap(vec![s]), now).len()
        };
        for open in [0, 1] {
            assert_eq!(after(open, blocked(GUESS, true, open)), 0, "{open}");
            // Its own dialog or prompt is another wait than its board's.
            for needs in ["answer: A? (A / B)", "approve Bash: ls"] {
                assert_eq!(after(open, blocked(needs, true, open)), 1, "{open} {needs}");
            }
        }
        // Its flag pushes, and is reminded of: nothing else goes on.
        let mut d = seen(with_board(SessionState::Working, "", true, 0), now);
        let up = flagged(blocked(GUESS, true, 0), "Plug in your iPhone", 1);
        assert_eq!(d.next(&snap(vec![up]), now).len(), 1);
        assert_eq!(d.waits().len(), 1);
        // Once an empty board goes stale, the wait counts again.
        let mut d = seen(blocked(GUESS, true, 0), now);
        assert_eq!(d.next(&snap(vec![blocked(GUESS, false, 0)]), now).len(), 1);
    }

    #[test]
    fn a_board_pushes_when_its_questions_go_from_none_to_some() {
        let now = Instant::now();
        let mut d = seen(with_board(SessionState::Working, "", true, 0), now);
        let mut pushes = |state, live, waiting| {
            let t = d.next(&snap(vec![with_board(state, GUESS, live, waiting)]), now);
            assert!(t.iter().all(|t| t.event == PushEvent::NeedsInput && t.asks));
            (t.len(), d.waits().len())
        };
        use SessionState::{Blocked, Done, Working};
        assert_eq!(pushes(Working, true, 1), (1, 1), "whatever it does");
        assert_eq!(pushes(Working, true, 3), (0, 1), "more join");
        // Its turn ends, on a guess or not, and the next one begins.
        for state in [Blocked, Working, Done, Working] {
            assert_eq!(pushes(state, true, 2), (0, 1), "{state:?}");
        }
        assert_eq!(pushes(Working, true, 0), (0, 0), "all answered");
        assert_eq!(pushes(Working, true, 1), (1, 1), "a new one");
    }

    /// A minute, what session "a" is at then (state, needs, and its board: live, open), the pushes
    /// for that, and how many minutes ago its wait began.
    type Step<'a> = (
        u64,
        SessionState,
        &'a str,
        Option<(bool, u32)>,
        &'a [PushEvent],
        Option<u64>,
    );

    fn told_in_turn(d: &mut Detector, t0: Instant, steps: &[Step]) {
        for (minute, state, needs, board, want, since) in steps {
            let now = t0 + Duration::from_secs(60 * minute);
            let (live, open) = board.unwrap_or_default();
            let mut s = with_board(*state, needs, live, open);
            s.info.board = s.info.board.filter(|_| board.is_some());
            let got: Vec<_> = d
                .next(&snap(vec![s]), now)
                .iter()
                .map(|t| t.event)
                .collect();
            assert_eq!(got, *want, "minute {minute}");
            if got.contains(&PushEvent::NeedsInput) {
                d.told_question("a");
            }
            let ago = |w: &Wait| now.duration_since(w.since).as_secs() / 60;
            let began = d.waits().first().map(|(w, _)| ago(w));
            assert_eq!(began, *since, "minute {minute}");
        }
    }

    const NEEDS: &[PushEvent] = &[PushEvent::NeedsInput];
    const DONE: &[PushEvent] = &[PushEvent::Finished];

    #[test]
    fn a_stale_board_silences_nothing_new() {
        use SessionState::{Blocked, Done, Working};
        let t0 = Instant::now();
        let (live, stale) = (Some((true, 1)), Some((false, 1)));
        // Seen filled, there at the start, and first seen stale by a new server.
        for ((was, open), first, since) in [
            ((true, 0), NEEDS, 0),
            ((true, 1), &[][..], 1),
            ((false, 1), &[][..], 1),
        ] {
            let mut d = seen(with_board(Working, "", was, open), t0);
            told_in_turn(&mut d, t0, &[(1, Working, "", live, first, Some(since))]);
            told_in_turn(
                &mut d,
                t0,
                &[
                    (20, Working, "", stale, &[], None),
                    (21, Done, "", stale, DONE, None),
                    (22, Working, "", stale, &[], None),
                    // A question that begins now is its own, with its own reminders.
                    (23, Blocked, "Which region?", stale, NEEDS, Some(0)),
                    (24, Blocked, "Which region?", stale, &[], Some(1)),
                    (25, Working, "", stale, &[], None),
                    (26, Blocked, "And which zone?", stale, NEEDS, Some(0)),
                    (27, Working, "", stale, &[], None),
                ],
            );
            // The same questions are no news when it is back.
            let back = with_board(Working, "", true, 1);
            let t = d.next(&snap(vec![back]), t0 + Duration::from_secs(60 * 30));
            assert!(t.is_empty());
            assert_eq!(d.waits().len(), 1);
        }
        let mut s = with_board(Working, "", false, 1);
        assert!(!waits(&s) && !needs_owner(&s));
        s.info.board.as_mut().unwrap().live = true;
        assert!(waits(&s) && needs_owner(&s));
    }

    #[test]
    fn a_guess_from_before_its_board_went_stale_is_still_of_that() {
        use SessionState::{Blocked, Working};
        let t0 = Instant::now();
        let mut d = seen(with_board(Working, "", true, 0), t0);
        let (live, stale) = (Some((true, 1)), Some((false, 1)));
        told_in_turn(
            &mut d,
            t0,
            &[
                (1, Working, "", live, NEEDS, Some(0)),
                (2, Blocked, GUESS, live, &[], Some(1)),
                // The list shows it by the guess, so it is reminded of.
                (12, Blocked, GUESS, stale, &[], Some(11)),
                (13, Blocked, GUESS, live, &[], Some(12)),
                (23, Blocked, GUESS, stale, &[], Some(22)),
                // The same words after another turn are said anew.
                (24, Working, "", stale, &[], None),
                (25, Blocked, GUESS, stale, NEEDS, Some(0)),
            ],
        );
        // Nobody was told of the board: then the guess is news.
        let mut d = seen(with_board(Working, "", true, 0), t0);
        d.next(&snap(vec![with_board(Blocked, GUESS, true, 1)]), t0);
        let t = d.next(&snap(vec![with_board(Blocked, GUESS, false, 1)]), t0);
        assert_eq!(t.len(), 1);
    }

    /// The words may stay as they were when a limit stops the session.
    #[test]
    fn a_stop_by_a_limit_after_a_guess_pushes() {
        use SessionState::{Blocked, Working};
        let now = Instant::now();
        let mut d = seen(with_board(Working, "", true, 0), now);
        d.next(&snap(vec![with_board(Working, "", true, 1)]), now);
        d.told_question("a");
        let guess = || with_board(Blocked, GUESS, true, 1);
        for _ in 0..2 {
            assert!(d.next(&snap(vec![guess()]), now).is_empty());
        }
        let mut stopped = guess();
        stopped.info.detail = Some("You've hit your session limit \u{b7} resets 3pm".into());
        let t = d.next(&snap(vec![stopped.clone()]), now);
        assert_eq!(events(&t), [("a", PushEvent::NeedsInput)]);
        assert!(d.next(&snap(vec![stopped]), now).is_empty(), "once");
    }

    /// An empty board says nothing of what is read in the text: that is news once it counts, but
    /// not each time the board goes stale.
    #[test]
    fn a_guess_beside_an_empty_board_pushes_once_a_turn() {
        use SessionState::{Blocked, Working};
        let t0 = Instant::now();
        let (live, stale) = (Some((true, 0)), Some((false, 0)));
        let mut d = seen(with_board(Blocked, GUESS, true, 0), t0);
        told_in_turn(
            &mut d,
            t0,
            &[
                (10, Blocked, GUESS, stale, NEEDS, Some(0)),
                (15, Blocked, GUESS, live, &[], None),
                (25, Blocked, GUESS, stale, &[], Some(15)),
                (30, Blocked, GUESS, live, &[], None),
                (40, Blocked, GUESS, stale, &[], Some(30)),
                // Another turn ended on other words.
                (42, Blocked, "Which region?", live, &[], None),
                (44, Blocked, "Which region?", stale, NEEDS, Some(0)),
                (45, Working, "", live, &[], None),
                (46, Blocked, GUESS, live, &[], None),
                (56, Blocked, GUESS, stale, NEEDS, Some(0)),
            ],
        );
    }

    #[test]
    fn a_board_is_known_again_by_its_version() {
        let t0 = Instant::now();
        // Gone, or stale.
        for away in [None, Some(false)] {
            let at = |minute: u64, board: Option<(bool, &str)>, d: &mut Detector| {
                let mut s = with_board(SessionState::Working, "", true, 1);
                s.info.board = board.map(|(live, version)| crate::fleet::proto::SessionBoard {
                    live,
                    version: version.into(),
                    waiting: 1,
                    ..Default::default()
                });
                let pushed = d.next(&snap(vec![s]), t0 + Duration::from_secs(60 * minute));
                (pushed.len(), d.boards_away().len())
            };
            let left = |version| away.map(|live| (live, version));
            let mut d = seen(with_board(SessionState::Working, "", true, 0), t0);
            assert_eq!(at(1, Some((true, "v1")), &mut d), (1, 0));
            d.told_question("a");
            // Away for a moment: the phone keeps it, and whatever is there then goes on with it.
            assert_eq!(at(2, left("v1"), &mut d), (0, 1));
            assert_eq!(at(6, left("v1"), &mut d), (0, 1));
            assert_eq!(at(6, Some((true, "v2")), &mut d), (0, 0));
            // For longer: the phone forgets it, and only another board is news, once.
            assert_eq!(at(10, left("v2"), &mut d), (0, 1));
            assert_eq!(at(15, left("v2"), &mut d), (0, 0));
            assert_eq!(at(600, Some((true, "v2")), &mut d), (0, 0));
            assert_eq!(at(610, left("v2"), &mut d), (0, 1));
            assert_eq!(at(1200, left("v2"), &mut d), (0, 0));
            assert_eq!(at(1201, Some((true, "v3")), &mut d), (1, 0));
            d.told_question("a");
            assert_eq!(at(1202, Some((true, "v4")), &mut d), (0, 0));
            // An empty board is not away. Nor is one known that no push told of.
            d.next(
                &snap(vec![with_board(SessionState::Working, "", true, 0)]),
                t0,
            );
            assert_eq!(at(1203, Some((true, "v4")), &mut d), (1, 0));
            assert_eq!(at(1204, left("v4"), &mut d), (0, 0));
            assert_eq!(at(1205, Some((true, "v4")), &mut d), (1, 0));
        }
        // First seen stale by a new server: another one is news from the start.
        let of = |live, version: &str| {
            let mut s = with_board(SessionState::Working, "", live, 1);
            s.info.board.as_mut().unwrap().version = version.into();
            s
        };
        for (version, news) in [("v1", 0), ("v2", 1)] {
            let mut d = seen(of(false, "v1"), t0);
            assert!(d.next(&snap(vec![of(false, "v1")]), t0).is_empty());
            let t = d.next(&snap(vec![of(true, version)]), t0);
            assert_eq!(t.len(), news, "{version}");
        }
        // One that is live then is reminded of once.
        assert!(seen(of(true, "v1"), t0).waits()[0].0.baseline);
    }

    #[test]
    fn more_questions_on_a_board_never_put_off_its_next_reminder() {
        use SessionState::{Blocked, Working};
        let t0 = Instant::now();
        let mut d = seen(with_board(Working, "", true, 0), t0);
        let live = |n| Some((true, n));
        let steps: &[Step] = &[
            (1, Working, "", live(2), NEEDS, Some(0)),
            (6, Working, "", live(3), &[], Some(5)),
            // Nor does a question of its own.
            (20, Blocked, "answer: A? (A / B)", live(3), NEEDS, Some(0)),
            (22, Working, "", live(3), &[], Some(21)),
        ];
        told_in_turn(&mut d, t0, steps);
        // Once one went out, more questions bring new ones.
        d.reminded("a");
        let steps: &[Step] = &[
            (40, Working, "", live(2), &[], Some(39)),
            (41, Working, "", live(3), &[], Some(0)),
            (42, Working, "", live(4), &[], Some(1)),
        ];
        told_in_turn(&mut d, t0, steps);
        // One that was there at the start is reminded of once, but fully once more join.
        let mut d = seen(with_board(Working, "", true, 1), t0);
        assert!(d.waits()[0].0.baseline);
        d.next(&snap(vec![with_board(Working, "", true, 2)]), t0);
        assert!(!d.waits()[0].0.baseline);
    }

    #[test]
    fn a_peers_turn_ends_with_it_though_questions_wait_on_the_board() {
        let now = Instant::now();
        let at = |state, origin: &str| {
            let mut s = with_board(state, "", true, 1);
            s.info.turn_origin = Some(origin.into());
            s
        };
        let mut d = seen(at(SessionState::Working, "peer"), now);
        d.next(&snap(vec![at(SessionState::Done, "peer")]), now);
        // The owner's turn, and all is answered meanwhile.
        d.next(&snap(vec![at(SessionState::Working, "human")]), now);
        let mut done = at(SessionState::Done, "human");
        done.info.board.as_mut().unwrap().waiting = 0;
        assert_eq!(
            events(&d.next(&snap(vec![done]), now)),
            [("a", PushEvent::Finished)]
        );
    }

    #[test]
    fn a_board_there_at_the_start_is_known() {
        let now = Instant::now();
        for live in [true, false] {
            let mut d = seen(with_board(SessionState::Working, "", live, 1), now);
            let back = with_board(SessionState::Working, "", true, 1);
            assert!(d.next(&snap(vec![back]), now).is_empty());
            assert!(d.waits()[0].0.baseline);
        }
    }

    #[test]
    fn a_flag_and_a_board_are_one_push_only_shortly_after_each_other() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let plain = |waiting| snap(vec![with_board(SessionState::Working, "", true, waiting)]);
        let up = |what: &str, waiting| {
            let s = with_board(SessionState::Working, "", true, waiting);
            snap(vec![flagged(s, what, 1)])
        };
        let start = || {
            let d = seen(with_board(SessionState::Working, "", true, 0), t0);
            assert!(d.told_by_flag().is_empty());
            d
        };
        // Together.
        let mut d = start();
        let t = d.next(&up(PLUG, 1), at(1));
        assert_eq!(tells(&t), [(Some(PLUG), true)]);
        assert!(d.next(&up(PLUG, 2), at(2)).is_empty());
        for (gap, one) in [(30, true), (120, true), (121, false), (600, false)] {
            // The flag first: its push told the owner to look, if it reached them.
            for told in [true, false] {
                let mut d = start();
                assert_eq!(d.next(&up(PLUG, 0), at(1)).len(), 1);
                if told {
                    d.told("a", PLUG);
                }
                let t = d.next(&up(PLUG, 1), at(1 + gap));
                assert_eq!(t.is_empty(), told && one, "{gap}");
                assert_eq!(d.told_by_flag().len(), usize::from(told && one), "{gap}");
            }
            // The board first: the flag is a late one, which goes only if the board's push did
            // not, or one of its own.
            let mut d = start();
            assert_eq!(d.next(&plain(1), at(1)).len(), 1);
            let t = d.next(&up(PLUG, 2), at(1 + gap));
            assert_eq!(d.late_flags().len(), usize::from(one), "{gap}");
            let own = [(Some(PLUG), false)];
            assert_eq!(tells(&t), if one { &own[..0] } else { &own }, "{gap}");
        }
        // One flag shares the push. The next one, right after it, is news.
        let mut d = start();
        d.next(&plain(1), at(1));
        d.next(&up(PLUG, 1), at(10));
        assert_eq!(d.next(&up("Unlock it", 1), at(20)).len(), 1);
        let mut d = start();
        d.next(&up(PLUG, 0), at(1));
        d.told("a", PLUG);
        assert!(d.next(&up(PLUG, 1), at(10)).is_empty());
        assert_eq!(d.next(&up("Unlock it", 1), at(20)).len(), 1);
    }

    #[test]
    fn a_flag_beside_a_board_there_at_the_start_pushes() {
        let now = Instant::now();
        let mut d = seen(with_board(SessionState::Working, "", true, 1), now);
        let s = with_board(SessionState::Working, "", true, 1);
        let t = d.next(&snap(vec![flagged(s, PLUG, 1)]), now);
        assert_eq!(tells(&t), [(Some(PLUG), false)]);
    }

    #[test]
    fn a_question_of_its_own_beside_its_board_gets_its_own_reminders() {
        let t0 = Instant::now();
        let at = |m: u64| t0 + Duration::from_secs(60 * m);
        let mut d = seen(with_board(SessionState::Working, "", true, 0), t0);
        d.next(
            &snap(vec![with_board(SessionState::Working, "", true, 1)]),
            at(1),
        );
        assert_eq!(d.waits()[0].0.since, at(1));
        let ask = with_board(SessionState::Blocked, "answer: A? (A / B)", true, 1);
        d.next(&snap(vec![ask]), at(9));
        assert_eq!(d.waits()[0].0.since, at(9));
    }

    #[test]
    fn a_question_there_at_the_start_is_news_once_it_comes_back() {
        let mut d = Detector::default();
        let now = Instant::now();
        // Its machine reports before that of the session that has it on its board.
        assert!(d.next(&asking("Which one?", false), now).is_empty());
        assert!(d.next(&asking("Which one?", true), now).is_empty());
        assert_eq!(d.next(&asking("Which one?", false), now).len(), 1);
    }

    #[test]
    fn dialogs_in_the_same_words_are_told_apart_by_their_ids() {
        let mut d = Detector::default();
        let now = Instant::now();
        let at = |id: Option<&str>, covered| {
            let mut s = asking("answer: One?", covered);
            s.sessions[0].info.dialog = id.map(str::to_owned);
            s
        };
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        assert_eq!(d.next(&at(None, false), now).len(), 1);
        d.told_question("a");
        assert!(d.next(&at(Some("d1"), true), now).is_empty());
        assert!(d.next(&at(Some("d1"), false), now).is_empty(), "the same");
        assert!(d.next(&at(Some("d2"), true), now).is_empty());
        assert_eq!(d.next(&at(Some("d2"), false), now).len(), 1);
        // One that was not in the transcript, and is by now.
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        assert_eq!(d.next(&at(Some("unwritten:1"), false), now).len(), 1);
        d.told_question("a");
        assert!(d.next(&at(Some("unwritten:1"), true), now).is_empty());
        assert!(d.next(&at(Some("d3"), false), now).is_empty(), "the same");
        assert!(d.next(&at(Some("unwritten:2"), true), now).is_empty());
        assert!(d.next(&at(Some("unwritten:3"), true), now).is_empty());
        assert_eq!(d.next(&at(Some("unwritten:4"), false), now).len(), 1);
    }

    #[test]
    fn an_automated_session_pushes_nothing_and_untagging_it_is_not_news() {
        let mut d = Detector::default();
        let now = Instant::now();
        let tagged = |state| {
            let mut s = sess("a", state);
            s.info.automated = Some(Default::default());
            snap(vec![s])
        };
        d.next(&tagged(SessionState::Working), now);
        assert!(d.next(&tagged(SessionState::Blocked), now).is_empty());
        assert!(d.waits().is_empty(), "no reminders either");
        d.next(&tagged(SessionState::Working), now);
        assert!(d.next(&tagged(SessionState::Done), now).is_empty());
        d.next(&tagged(SessionState::Blocked), now);
        let mine = |state| snap(vec![sess("a", state)]);
        assert!(d.next(&mine(SessionState::Blocked), now).is_empty());
        d.next(&mine(SessionState::Working), now);
        assert_eq!(
            events(&d.next(&mine(SessionState::Blocked), now)),
            [("a", PushEvent::NeedsInput)]
        );
    }

    /// One that waits when its assistant is paused was for that to answer until then.
    #[test]
    fn what_waits_when_its_assistant_is_paused_is_news() {
        let now = Instant::now();
        for flag in [false, true] {
            let waits = match flag {
                true => blocked(flagged(sess("a", SessionState::Working), "Plug it in", 1)),
                false => sess("a", SessionState::Blocked),
            };
            let mut tagged = waits.clone();
            tagged.info.automated = Some(Default::default());
            let mut theirs = waits;
            theirs.info.own_again = true;
            let mut d = Detector::default();
            d.next(&snap(vec![sess("a", SessionState::Working)]), now);
            for _ in 0..2 {
                assert!(d.next(&snap(vec![tagged.clone()]), now).is_empty());
                let told = d.next(&snap(vec![theirs.clone()]), now);
                assert_eq!(events(&told), [("a", PushEvent::NeedsInput)], "{flag}");
                assert!(d.next(&snap(vec![theirs.clone()]), now).is_empty(), "once");
            }
        }
        // What a push told of stays told while its tag comes and goes with a board that has its question.
        let asks = |f: fn(&mut SessionInfo)| {
            let mut s = sess("a", SessionState::Blocked);
            s.info.needs = Some("Which colour?".into());
            f(&mut s.info);
            snap(vec![s])
        };
        let theirs = asks(|i| i.own_again = true);
        let covered = asks(|i| {
            i.automated = Some(Default::default());
            i.with = Some(With::default());
        });
        let mut d = Detector::default();
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        d.next(&asks(|i| i.automated = Some(Default::default())), now);
        assert_eq!(d.next(&theirs, now).len(), 1);
        d.told_question("a");
        for _ in 0..2 {
            assert!(d.next(&covered, now).is_empty());
            assert!(d.next(&theirs, now).is_empty(), "told already");
        }
    }

    #[test]
    fn peer_started_turn_does_not_push_finished() {
        let mut d = Detector::default();
        let now = Instant::now();
        let mut working = sess("a", SessionState::Working);
        working.info.turn_origin = Some("peer".into());
        d.next(&snap(vec![working]), now);
        let mut done = sess("a", SessionState::Done);
        done.info.turn_origin = Some("peer".into());
        assert!(d.next(&snap(vec![done]), now).is_empty());
        // The owner's own turn still finishes out loud.
        let mut working = sess("b", SessionState::Working);
        working.info.turn_origin = Some("human".into());
        d.next(&snap(vec![working]), now);
        let mut done = sess("b", SessionState::Done);
        done.info.turn_origin = Some("human".into());
        assert_eq!(
            events(&d.next(&snap(vec![done]), now)),
            [("b", PushEvent::Finished)]
        );
    }

    #[test]
    fn a_turn_keeps_the_origin_it_started_with() {
        let with = |id: &str, state, origin: &str| {
            let mut s = sess(id, state);
            s.info.turn_origin = Some(origin.into());
            s
        };
        let mut d = Detector::default();
        let now = Instant::now();
        // The owner starts a long turn; a peer message lands mid-turn.
        d.next(&snap(vec![with("a", SessionState::Done, "human")]), now);
        d.next(&snap(vec![with("a", SessionState::Working, "human")]), now);
        d.next(&snap(vec![with("a", SessionState::Working, "peer")]), now);
        assert_eq!(
            events(&d.next(&snap(vec![with("a", SessionState::Done, "peer")]), now)),
            [("a", PushEvent::Finished)],
            "the owner's turn still finishes out loud"
        );
        // A peer starts a turn; the owner types into it mid-turn.
        d.next(&snap(vec![with("b", SessionState::Done, "human")]), now);
        d.next(&snap(vec![with("b", SessionState::Working, "peer")]), now);
        d.next(&snap(vec![with("b", SessionState::Working, "human")]), now);
        assert!(d
            .next(&snap(vec![with("b", SessionState::Done, "human")]), now)
            .is_empty());
    }

    #[test]
    fn a_turn_keeps_its_origin_through_a_wait_for_input() {
        let with = |id: &str, state, origin: &str| {
            let mut s = sess(id, state);
            s.info.turn_origin = Some(origin.into());
            s
        };
        let mut d = Detector::default();
        let now = Instant::now();
        // The owner's turn stops for a question; a peer message lands while it waits; the owner
        // answers and the turn goes on to the end.
        d.next(&snap(vec![with("a", SessionState::Done, "human")]), now);
        d.next(&snap(vec![with("a", SessionState::Working, "human")]), now);
        d.next(&snap(vec![with("a", SessionState::Blocked, "human")]), now);
        d.next(&snap(vec![with("a", SessionState::Blocked, "peer")]), now);
        d.next(&snap(vec![with("a", SessionState::Working, "peer")]), now);
        assert_eq!(
            events(&d.next(&snap(vec![with("a", SessionState::Done, "peer")]), now)),
            [("a", PushEvent::Finished)],
            "the owner's turn still finishes out loud after a wait"
        );
        // A peer's turn stops for a question the owner answers: still the peer's turn.
        d.next(&snap(vec![with("b", SessionState::Done, "human")]), now);
        d.next(&snap(vec![with("b", SessionState::Working, "peer")]), now);
        d.next(&snap(vec![with("b", SessionState::Blocked, "peer")]), now);
        d.next(&snap(vec![with("b", SessionState::Working, "human")]), now);
        assert!(d
            .next(&snap(vec![with("b", SessionState::Done, "human")]), now)
            .is_empty());
    }

    #[test]
    fn peer_started_turn_still_pushes_needs_input() {
        let mut d = Detector::default();
        let now = Instant::now();
        let mut working = sess("a", SessionState::Working);
        working.info.turn_origin = Some("peer".into());
        d.next(&snap(vec![working]), now);
        let mut blocked = sess("a", SessionState::Blocked);
        blocked.info.turn_origin = Some("peer".into());
        assert_eq!(
            events(&d.next(&snap(vec![blocked]), now)),
            [("a", PushEvent::NeedsInput)]
        );
    }

    #[test]
    fn a_cron_cycle_ending_is_not_finished() {
        use crate::fleet::proto::Activity;
        let mut d = Detector::default();
        let now = Instant::now();
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        let mut parked = sess("a", SessionState::Done);
        parked.info.activity = Some(Activity {
            kind: ActivityKind::Scheduled,
            ..Activity::default()
        });
        assert!(d.next(&snap(vec![parked]), now).is_empty());
    }

    #[test]
    fn finished_waits_for_the_background_work_a_turn_started() {
        use crate::fleet::proto::Activity;
        let mut d = Detector::default();
        let now = Instant::now();
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        // The turn ends while its subagents and shells run on: not finished yet.
        let mut fanned_out = sess("a", SessionState::Done);
        fanned_out.info.activity = Some(Activity {
            kind: ActivityKind::Background,
            ..Activity::default()
        });
        assert!(d.next(&snap(vec![fanned_out]), now).is_empty());
        // The last of them ends: now it is.
        assert_eq!(
            events(&d.next(&snap(vec![sess("a", SessionState::Done)]), now)),
            [("a", PushEvent::Finished)]
        );
    }

    #[test]
    fn a_session_that_vanishes_and_returns_unchanged_is_no_news() {
        let mut d = Detector::default();
        let now = Instant::now();
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        assert_eq!(
            d.next(&snap(vec![sess("a", SessionState::Blocked)]), now)
                .len(),
            1
        );
        assert!(d.next(&snap(vec![]), now).is_empty());
        assert!(d
            .next(&snap(vec![sess("a", SessionState::Blocked)]), now)
            .is_empty());
        // Unblocked then blocked again is a new wait.
        d.next(&snap(vec![sess("a", SessionState::Working)]), now);
        assert_eq!(
            d.next(&snap(vec![sess("a", SessionState::Blocked)]), now)
                .len(),
            1
        );
    }

    #[test]
    fn a_machine_s_first_report_is_its_baseline() {
        // The server just started (nothing persisted): an empty snapshot, then mini-1 reports
        // sessions that were already blocked. No push for those; one when another turns blocked.
        let mut d = Detector::default();
        let now = Instant::now();
        assert!(d.next(&snap(vec![]), now).is_empty());
        let first = snap(vec![
            sess("a", SessionState::Blocked),
            sess("b", SessionState::Working),
        ]);
        assert!(d.next(&first, now).is_empty(), "already blocked: no push");
        let t = d.next(
            &snap(vec![
                sess("a", SessionState::Blocked),
                sess("b", SessionState::Blocked),
            ]),
            now,
        );
        assert_eq!(events(&t), [("b", PushEvent::NeedsInput)]);

        // A second machine joining later starts with its own baseline too.
        let mut other = sess("c", SessionState::Blocked);
        other.machine = "studio-2".into();
        let mut both = snap(vec![
            sess("a", SessionState::Blocked),
            sess("b", SessionState::Blocked),
        ]);
        both.sessions.push(other);
        assert!(d.next(&both, now).is_empty());
    }

    #[test]
    fn a_machine_back_after_being_forgotten_starts_a_new_baseline() {
        let mut d = Detector::default();
        let t0 = Instant::now();
        d.next(&snap(vec![sess("a", SessionState::Working)]), t0);
        let later = t0 + FORGET_AFTER + Duration::from_secs(1);
        assert!(d.next(&snap(vec![]), later).is_empty());
        assert!(
            d.next(&snap(vec![sess("a", SessionState::Blocked)]), later)
                .is_empty(),
            "the machine's first report after being forgotten is a baseline"
        );
    }

    #[test]
    fn an_online_machine_with_no_sessions_has_a_baseline() {
        let mut d = Detector::default();
        let now = Instant::now();
        let mut s = snap(vec![]);
        s.machines.push(crate::fleet::proto::MachineInfo {
            name: "mini-1".into(),
            online: true,
            ..Default::default()
        });
        d.next(&s, now);
        let t = d.next(&snap(vec![sess("a", SessionState::Blocked)]), now);
        assert_eq!(
            events(&t),
            [("a", PushEvent::NeedsInput)],
            "a new session that blocks"
        );
    }

    #[test]
    fn waits_carry_their_start_and_whether_it_is_known() {
        let mut d = Detector::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(60);
        let t2 = t0 + Duration::from_secs(120);
        let w = |d: &Detector| -> Vec<(String, Duration, bool)> {
            d.waits()
                .iter()
                .map(|(w, t)| {
                    assert_eq!(t.event, PushEvent::Reminder);
                    (w.session_id.clone(), w.since - t0, w.baseline)
                })
                .collect()
        };
        // Already waiting in the machine's first report: its start is unknown.
        d.next(
            &snap(vec![
                sess("a", SessionState::Blocked),
                sess("b", SessionState::Working),
            ]),
            t0,
        );
        assert_eq!(w(&d), [("a".into(), Duration::ZERO, true)]);
        // "b" starts waiting at t1: known. "a" keeps its start.
        d.next(
            &snap(vec![
                sess("a", SessionState::Blocked),
                sess("b", SessionState::Blocked),
            ]),
            t1,
        );
        assert_eq!(
            w(&d),
            [
                ("a".into(), Duration::ZERO, true),
                ("b".into(), Duration::from_secs(60), false)
            ]
        );
        // "a" answered and waiting again at t2: a new, known wait. "b" answered: gone.
        d.next(&snap(vec![sess("a", SessionState::Working)]), t2);
        assert!(w(&d).is_empty());
        d.next(&snap(vec![sess("a", SessionState::Blocked)]), t2);
        assert_eq!(w(&d), [("a".into(), Duration::from_secs(120), false)]);
    }

    const PHONE: &str = "Plug in your iPhone";

    /// `s` with its agent's flag `what`, raised at `since`.
    fn flagged(mut s: FleetSession, what: &str, since: u64) -> FleetSession {
        s.info.needs_you = Some(NeedsYou {
            what: what.into(),
            source: FlagSource::Agent,
            since,
            ..NeedsYou::default()
        });
        s
    }

    /// `s` with the flag `what` of its background shell `id`.
    fn shell_flagged(mut s: FleetSession, what: &str, id: &str) -> FleetSession {
        s.info.needs_you = Some(NeedsYou {
            what: what.into(),
            source: FlagSource::Shell,
            shell_id: Some(id.into()),
            ..NeedsYou::default()
        });
        s
    }

    /// `s`, whose flag's shell has ended.
    fn ended(mut s: FleetSession) -> FleetSession {
        s.info.needs_you.as_mut().unwrap().ended = true;
        s
    }

    /// `s`, whose flag the owner was told of before this server started.
    fn known(mut s: FleetSession) -> FleetSession {
        s.info.needs_you.as_mut().unwrap().told = true;
        s
    }

    fn blocked(mut s: FleetSession) -> FleetSession {
        s.info.needs_you.as_mut().unwrap().blocked = true;
        s
    }

    fn doing(mut s: FleetSession, kind: ActivityKind) -> FleetSession {
        s.info.activity = Some(crate::fleet::proto::Activity {
            kind,
            ..Default::default()
        });
        s
    }

    fn working() -> FleetSession {
        sess("a", SessionState::Working)
    }

    /// What each push of `t` tells of: its flag, and whether it asks a question.
    fn tells(t: &[Transition]) -> Vec<(Option<&str>, bool)> {
        t.iter()
            .map(|t| {
                assert_eq!(t.event, PushEvent::NeedsInput);
                (t.what.as_deref(), t.asks)
            })
            .collect()
    }

    /// A detector that has seen "a" at work.
    fn watching(now: Instant) -> Detector {
        let mut d = Detector::default();
        d.next(&snap(vec![working()]), now);
        d
    }

    #[test]
    fn a_new_flag_pushes_once() {
        let now = Instant::now();
        let mut d = watching(now);
        let up = snap(vec![flagged(working(), PHONE, 1)]);
        assert_eq!(tells(&d.next(&up, now)), [(Some(PHONE), false)]);
        assert!(d.next(&up, now).is_empty());
        // That it blocks now is no news of its own.
        let stuck = snap(vec![blocked(flagged(working(), PHONE, 1))]);
        assert!(d.next(&stuck, now).is_empty());
        // Settled, then raised again.
        assert!(d.next(&snap(vec![working()]), now).is_empty());
        assert_eq!(tells(&d.next(&up, now)), [(Some(PHONE), false)]);
        // The same, with no look at the fleet in between.
        let again = snap(vec![flagged(working(), PHONE, 2)]);
        assert_eq!(tells(&d.next(&again, now)), [(Some(PHONE), false)]);
    }

    #[test]
    fn a_told_flag_in_a_machine_s_first_report_is_no_news() {
        let mut d = Detector::default();
        let now = Instant::now();
        let up = snap(vec![known(blocked(flagged(working(), PHONE, 1)))]);
        assert!(d.next(&up, now).is_empty());
        assert!(d.next(&up, now).is_empty());
        let (w, _) = &d.waits()[0];
        assert!(w.baseline, "nobody knows since when it blocks");
    }

    #[test]
    fn a_flag_nobody_was_told_of_is_news_in_a_machine_s_first_report() {
        let now = Instant::now();
        // Of a question that stands beside it nobody knows whether it is new.
        for state in [SessionState::Working, SessionState::Blocked] {
            let mut d = Detector::default();
            let up = snap(vec![blocked(flagged(sess("a", state), PHONE, 1))]);
            assert_eq!(tells(&d.next(&up, now)), [(Some(PHONE), false)]);
            assert!(d.next(&up, now).is_empty(), "once");
            let (w, _) = d.waits().last().unwrap();
            assert!(!w.baseline, "its reminders count from this push");
        }
    }

    #[test]
    fn a_flag_whose_shell_ended_is_no_news_until_it_is_started_again() {
        let now = Instant::now();
        let up = || shell_flagged(working(), PHONE, "b1");
        let mut d = watching(now);
        assert!(d.next(&snap(vec![ended(up())]), now).is_empty());
        assert_eq!(
            tells(&d.next(&snap(vec![up()]), now)),
            [(Some(PHONE), false)]
        );
        // Its push never went: it is due again with the next shell.
        assert!(d.next(&snap(vec![ended(up())]), now).is_empty());
        assert_eq!(d.next(&snap(vec![up()]), now).len(), 1);
        d.told("a", PHONE);
        assert!(d.next(&snap(vec![ended(up())]), now).is_empty());
        assert!(d.next(&snap(vec![up()]), now).is_empty());
    }

    #[test]
    fn a_flag_that_must_wait_is_news_once_it_may_go() {
        let t0 = Instant::now();
        let until = t0 + Duration::from_secs(120);
        let up = |state| {
            let mut s = blocked(shell_flagged(sess("a", state), PHONE, "b1"));
            s.info.needs_you.as_mut().unwrap().not_before = Some(until);
            s
        };
        let polls = snap(vec![up(SessionState::Working)]);
        let mut d = watching(t0);
        assert!(d.next(&polls, t0).is_empty());
        assert!(!d.waits().is_empty(), "its reminders count");
        let last = until - Duration::from_secs(1);
        assert!(d.next(&polls, last).is_empty());
        assert_eq!(tells(&d.next(&polls, until)), [(Some(PHONE), false)]);
        assert!(d.next(&polls, until).is_empty(), "once");
        // It ended before: nothing but the finish.
        let mut d = watching(t0);
        d.next(&polls, t0);
        let done = snap(vec![ended(up(SessionState::Done))]);
        assert_eq!(events(&d.next(&done, last)), [("a", PushEvent::Finished)]);
        assert!(d.next(&done, until).is_empty());
    }

    #[test]
    fn a_flag_whose_shell_ended_keeps_no_finish_back() {
        let now = Instant::now();
        let mut d = watching(now);
        d.next(&snap(vec![shell_flagged(working(), PHONE, "b1")]), now);
        let done = shell_flagged(sess("a", SessionState::Done), PHONE, "b1");
        let t = d.next(&snap(vec![ended(done)]), now);
        assert_eq!(events(&t), [("a", PushEvent::Finished)]);
        assert_eq!(t[0].what, None);
    }

    #[test]
    fn the_same_flag_after_an_offline_spell_is_no_news() {
        let now = Instant::now();
        let mut d = watching(now);
        let up = snap(vec![flagged(working(), PHONE, 1)]);
        assert_eq!(d.next(&up, now).len(), 1);
        assert!(d.next(&snap(vec![]), now).is_empty());
        assert!(d.next(&up, now + Duration::from_secs(600)).is_empty());
        // Raised while its machine was away: news.
        assert!(d.next(&snap(vec![]), now).is_empty());
        let other = snap(vec![flagged(working(), "Add the API key", 2)]);
        assert_eq!(
            tells(&d.next(&other, now)),
            [(Some("Add the API key"), false)]
        );
    }

    #[test]
    fn another_what_pushes_again() {
        let now = Instant::now();
        let mut d = watching(now);
        d.next(&snap(vec![flagged(working(), PHONE, 1)]), now);
        let other = snap(vec![flagged(working(), "Add the API key", 2)]);
        assert_eq!(
            tells(&d.next(&other, now)),
            [(Some("Add the API key"), false)]
        );
        assert!(d.next(&other, now).is_empty());
    }

    #[test]
    fn a_shell_s_flag_back_from_behind_the_agent_s_is_news_until_told() {
        const MOCK: &str = "Review the mock";
        let now = Instant::now();
        let shell = |id| snap(vec![shell_flagged(working(), MOCK, id)]);
        let agent = |what, since| snap(vec![flagged(working(), what, since)]);
        let mut d = watching(now);
        assert_eq!(d.next(&shell("b1"), now).len(), 1);
        // The agent's flags show first; the shell's is still there behind them.
        assert_eq!(d.next(&agent(PHONE, 1), now).len(), 1);
        assert_eq!(d.next(&agent("Add the API key", 2), now).len(), 1);
        assert_eq!(tells(&d.next(&shell("b1"), now)), [(Some(MOCK), false)]);
        assert!(d.next(&shell("b1"), now).is_empty(), "once");
        // Told: no news any more, nor is a restarted wait for the same thing.
        d.told("a", MOCK);
        assert_eq!(d.next(&agent(PHONE, 3), now).len(), 1);
        assert!(d.next(&shell("b1"), now).is_empty());
        assert!(d.next(&shell("b2"), now).is_empty());
        // Nor one the server says needs no telling.
        assert_eq!(d.next(&agent(PHONE, 4), now).len(), 1);
        let covered = known(shell_flagged(working(), "Look at the page", "b3"));
        assert!(d.next(&snap(vec![covered]), now).is_empty());
    }

    #[test]
    fn a_flag_blocks_when_nothing_else_goes_on() {
        use SessionState::{Done, Failed, Stopped, Working};
        let agent = |state| flagged(sess("a", state), PHONE, 1);
        let flag_blocks = |s: &FleetSession| flag_blocks(&s.info);
        assert!(!flag_blocks(&working()), "no flag");
        assert!(!flag_blocks(&agent(Working)));
        assert!(flag_blocks(&blocked(agent(Working))), "it says so");
        for state in [Done, Stopped, Failed] {
            assert!(flag_blocks(&agent(state)), "{state:?}");
            assert!(!flag_blocks(&doing(agent(state), ActivityKind::Background)));
        }
        for (kind, blocks) in [
            (ActivityKind::Active, false),
            (ActivityKind::Background, false),
            (ActivityKind::Stalled, false),
            (ActivityKind::Unknown, false),
            (ActivityKind::Idle, true),
            (ActivityKind::Scheduled, true),
        ] {
            assert_eq!(
                flag_blocks(&doing(agent(Working), kind)),
                blocks,
                "{kind:?}"
            );
        }
        // A shell's flag says itself whether anything else is pending.
        let shell = |state| shell_flagged(sess("a", state), PHONE, "b1");
        assert!(!flag_blocks(&shell(Done)));
        assert!(!flag_blocks(&doing(shell(Working), ActivityKind::Idle)));
        let shell = blocked(shell(Done));
        assert!(flag_blocks(&doing(shell, ActivityKind::Background)));
    }

    #[test]
    fn a_flag_on_a_working_session_gets_no_reminder() {
        let now = Instant::now();
        let mut d = watching(now);
        let up = flagged(working(), PHONE, 1);
        d.next(&snap(vec![up.clone()]), now);
        assert!(d.waits().is_empty());
        d.next(&snap(vec![doing(up, ActivityKind::Background)]), now);
        assert!(d.waits().is_empty());
    }

    #[test]
    fn reminders_start_once_the_flag_blocks() {
        let t0 = Instant::now();
        let at = |m: u64| t0 + Duration::from_secs(60 * m);
        let mut d = watching(t0);
        let up = |state| flagged(sess("a", state), PHONE, 1);
        let since = |d: &Detector| -> Vec<(Instant, bool, Option<String>)> {
            d.waits()
                .iter()
                .map(|(w, t)| {
                    assert_eq!((t.event, w.baseline), (PushEvent::Reminder, false));
                    (w.since, t.asks, t.what.clone())
                })
                .collect()
        };
        let phone = Some(PHONE.to_string());
        d.next(&snap(vec![up(SessionState::Working)]), at(1));
        d.next(&snap(vec![up(SessionState::Done)]), at(20));
        d.next(&snap(vec![up(SessionState::Done)]), at(30));
        assert_eq!(since(&d), [(at(20), false, phone.clone())]);
        // It asks something too: the question's own wait, beside the flag's.
        d.next(&snap(vec![blocked(up(SessionState::Blocked))]), at(40));
        let waits: Vec<_> = since(&d).into_iter().map(|(s, _, w)| (s, w)).collect();
        assert_eq!(waits, [(at(40), None), (at(20), phone.clone())]);
        // Answered: the flag's clock starts over, so nothing is overdue at once.
        d.next(&snap(vec![blocked(up(SessionState::Working))]), at(50));
        assert_eq!(since(&d), [(at(50), false, phone)]);
        // Another flag counts from its own start.
        let other = blocked(flagged(working(), "Add the API key", 2));
        d.next(&snap(vec![other]), at(60));
        assert_eq!(since(&d)[0].0, at(60));
        // At work again: none, but its clock runs on.
        let busy = flagged(working(), "Add the API key", 2);
        d.next(&snap(vec![busy.clone()]), at(70));
        assert!(d.waits()[0].0.paused);
        d.next(&snap(vec![blocked(busy)]), at(80));
        let (w, _) = &d.waits()[0];
        assert_eq!((w.since, w.paused), (at(60), false));
        // A shell's flag that comes back from behind the agent's counts afresh.
        let shell = || snap(vec![blocked(shell_flagged(working(), PHONE, "b1"))]);
        d.next(&shell(), at(90));
        let agents = blocked(flagged(working(), "Add the API key", 3));
        d.next(&snap(vec![agents]), at(100));
        d.next(&shell(), at(110));
        assert_eq!(since(&d)[0].0, at(110));
    }

    #[test]
    fn a_flag_on_an_automated_session_pushes_nothing() {
        let now = Instant::now();
        let mut d = watching(now);
        let mut auto = blocked(flagged(working(), PHONE, 1));
        auto.info.automated = Some(Default::default());
        assert!(d.next(&snap(vec![auto.clone()]), now).is_empty());
        assert!(d.waits().is_empty(), "no reminders either");
        // Untagged with the flag still up: no news.
        auto.info.automated = None;
        assert!(d.next(&snap(vec![auto]), now).is_empty());
    }

    #[test]
    fn a_session_that_already_waits_pushes_no_second_time_for_a_flag() {
        let now = Instant::now();
        let mut d = watching(now);
        let asks = sess("a", SessionState::Blocked);
        assert_eq!(
            tells(&d.next(&snap(vec![asks.clone()]), now)),
            [(None, true)]
        );
        assert!(d.late_flags().is_empty());
        let both = snap(vec![flagged(asks.clone(), PHONE, 1)]);
        assert!(d.next(&both, now).is_empty());
        assert_eq!(d.late_flags()[0].what.as_deref(), Some(PHONE));
        assert!(d.next(&both, now).is_empty());
        assert!(d.late_flags().is_empty());
        // Answered while the flag stands: the owner was told.
        let up = snap(vec![flagged(working(), PHONE, 1)]);
        assert!(d.next(&up, now).is_empty());
        // Both at once: one push that tells of both.
        d.next(&snap(vec![working()]), now);
        let both = snap(vec![flagged(asks.clone(), PHONE, 2)]);
        assert_eq!(tells(&d.next(&both, now)), [(Some(PHONE), true)]);
        // Answered and flagged in one step: it waits no more, so the flag is news.
        let mut d = watching(now);
        d.next(&snap(vec![asks]), now);
        assert_eq!(tells(&d.next(&up, now)), [(Some(PHONE), false)]);
    }

    #[test]
    fn a_finish_does_not_replace_a_standing_flag() {
        let now = Instant::now();
        let mut d = watching(now);
        d.next(&snap(vec![flagged(working(), PHONE, 1)]), now);
        let done = sess("a", SessionState::Done);
        let up = snap(vec![flagged(done.clone(), PHONE, 1)]);
        assert!(d.next(&up, now).is_empty());
        // Settled in the step it finishes in: nothing stands, so it is told.
        d.next(&snap(vec![flagged(working(), PHONE, 1)]), now);
        assert_eq!(
            events(&d.next(&snap(vec![done]), now)),
            [("a", PushEvent::Finished)]
        );
    }

    #[test]
    fn the_name_falls_back_to_project_then_id() {
        let mut s = sess("0123456789ab", SessionState::Blocked);
        s.info.name = " ".into();
        s.info.project = "example/app".into();
        assert_eq!(display_name(&s), "example/app");
        s.info.project.clear();
        assert_eq!(display_name(&s), "01234567");
    }

    #[test]
    fn a_question_ends_its_session_s_retry_wait_once() {
        let mut l = Limiter::new(Duration::ZERO);
        let t0 = Instant::now();
        for id in ["s1", "s2"] {
            l.flag_failed("dev", id, t0);
        }
        l.retry_now("s1");
        assert!(!l.retry_waits("dev", "s1", t0));
        assert!(l.retry_waits("dev", "s2", t0), "another session's stays");
        // Still refused: it waits as before.
        l.flag_failed("dev", "s1", t0);
        assert!(l.retry_waits("dev", "s1", t0 + RETRY_MIN - Duration::from_secs(1)));
        assert!(!l.retry_waits("dev", "s1", t0 + RETRY_MIN));
    }

    #[test]
    fn a_catch_up_skips_the_interval_but_counts_toward_the_cap() {
        let mut l = Limiter::new(Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(l.allow("dev", "s1", PushEvent::NeedsInput, t0));
        // The same session and event again at once: refused as a new push, fine as a catch-up.
        assert!(!l.allow("dev", "s1", PushEvent::NeedsInput, t0));
        assert!(l.allow_catch_up("dev", t0));
        for _ in 2..GLOBAL_CAP {
            assert!(l.allow_catch_up("dev", t0));
        }
        assert!(l.full("dev", t0));
        assert!(!l.allow_catch_up("dev", t0), "at the cap");
        assert!(!l.allow("dev", "s9", PushEvent::NeedsInput, t0));
        assert!(l.allow_catch_up("other", t0), "per device");
        assert!(
            l.allow_catch_up("dev", t0 + GLOBAL_WINDOW),
            "the window moved on"
        );
    }

    #[test]
    fn checking_the_cap_spends_none_of_it() {
        let mut l = Limiter::new(Duration::from_secs(60));
        let t0 = Instant::now();
        // Reminders only look: however often, the budget for new pushes stays whole.
        for _ in 0..100 {
            assert!(!l.full("dev", t0));
        }
        for i in 0..GLOBAL_CAP {
            assert!(l.allow("dev", &format!("s{i}"), PushEvent::NeedsInput, t0));
        }
        assert!(l.full("dev", t0), "at the cap");
        assert!(!l.full("other", t0), "per device");
        assert!(!l.full("dev", t0 + GLOBAL_WINDOW), "the window moved on");
    }

    #[test]
    fn the_limiter_spaces_repeats_and_caps_each_device() {
        let mut l = Limiter::new(Duration::from_secs(60));
        let t0 = Instant::now();
        assert!(l.allow("dev", "s1", PushEvent::NeedsInput, t0));
        assert!(!l.allow(
            "dev",
            "s1",
            PushEvent::NeedsInput,
            t0 + Duration::from_secs(59)
        ));
        assert!(
            l.allow("dev", "s1", PushEvent::Finished, t0),
            "another event"
        );
        assert!(
            l.allow("other", "s1", PushEvent::NeedsInput, t0),
            "another device"
        );
        assert!(l.allow(
            "dev",
            "s1",
            PushEvent::NeedsInput,
            t0 + Duration::from_secs(60)
        ));
        // 3 so far for `dev`; the cap stops it at 20 in ten minutes.
        let mut sent = 3;
        for i in 0..30 {
            if l.allow(
                "dev",
                &format!("x{i}"),
                PushEvent::NeedsInput,
                t0 + Duration::from_secs(61),
            ) {
                sent += 1;
            }
        }
        assert_eq!(sent, GLOBAL_CAP);
        assert!(!l.allow(
            "dev",
            "y",
            PushEvent::NeedsInput,
            t0 + Duration::from_secs(599)
        ));
        assert!(l.allow(
            "dev",
            "y",
            PushEvent::NeedsInput,
            t0 + Duration::from_secs(661)
        ));
        l.forget("dev");
        assert!(l.allow(
            "dev",
            "s1",
            PushEvent::NeedsInput,
            t0 + Duration::from_secs(662)
        ));
    }
}
