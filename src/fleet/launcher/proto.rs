//! What the launcher and its workers say to each other: one line per message over an anonymous
//! socket pair. A launcher stays for many releases, so this only ever grows, and both sides
//! ignore lines they don't know.

/// Launcher -> worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToWorker {
    /// You are the agent now: take the lock and start.
    Active,
    /// The version you asked for waits on standby: [`FromWorker::Switch`] when you are ready.
    Ready(String),
    /// It can't take over, and why.
    Failed(String, String),
}

/// Worker -> launcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromWorker {
    /// On standby: config loaded, signed in to the server. Its version.
    Ready(String),
    /// Start this version from its slot and keep it on standby.
    Try(String),
    /// I exit now: the version on standby takes over, on trial.
    Switch,
    /// The server accepted a report of mine.
    Heard,
    /// The server answers.
    Answers,
    /// The server doesn't answer.
    Silent,
}

/// `s` on one line.
fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl ToWorker {
    pub fn line(&self) -> String {
        match self {
            ToWorker::Active => "active\n".into(),
            ToWorker::Ready(v) => format!("ready {}\n", flat(v)),
            ToWorker::Failed(v, why) => format!("failed {} {}\n", flat(v), flat(why)),
        }
    }

    pub fn parse(line: &str) -> Option<ToWorker> {
        let line = line.trim();
        match line.split_once(' ') {
            None => (line == "active").then_some(ToWorker::Active),
            Some(("ready", v)) => Some(ToWorker::Ready(v.trim().to_owned())),
            Some(("failed", r)) => {
                let (v, why) = r.split_once(' ').unwrap_or((r, ""));
                Some(ToWorker::Failed(v.to_owned(), why.to_owned()))
            }
            Some(_) => None,
        }
    }
}

impl FromWorker {
    pub fn line(&self) -> String {
        match self {
            FromWorker::Ready(v) => format!("ready {}\n", flat(v)),
            FromWorker::Try(v) => format!("try {}\n", flat(v)),
            FromWorker::Switch => "switch\n".into(),
            FromWorker::Heard => "heard\n".into(),
            FromWorker::Answers => "answers\n".into(),
            FromWorker::Silent => "silent\n".into(),
        }
    }

    pub fn parse(line: &str) -> Option<FromWorker> {
        let line = line.trim();
        match line.split_once(' ') {
            Some(("ready", v)) => Some(FromWorker::Ready(v.trim().to_owned())),
            Some(("try", v)) => Some(FromWorker::Try(v.trim().to_owned())),
            Some(_) => None,
            None => match line {
                "switch" => Some(FromWorker::Switch),
                "heard" => Some(FromWorker::Heard),
                "answers" => Some(FromWorker::Answers),
                "silent" => Some(FromWorker::Silent),
                _ => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip_and_unknown_ones_are_ignored() {
        for m in [
            ToWorker::Active,
            ToWorker::Ready("1.70.0".into()),
            ToWorker::Failed("1.70.0".into(), "it exited (code 1)".into()),
        ] {
            assert_eq!(ToWorker::parse(&m.line()), Some(m));
        }
        for m in [
            FromWorker::Ready("1.70.0".into()),
            FromWorker::Try("1.70.0".into()),
            FromWorker::Switch,
            FromWorker::Heard,
            FromWorker::Answers,
            FromWorker::Silent,
        ] {
            assert_eq!(FromWorker::parse(&m.line()), Some(m));
        }
        assert_eq!(ToWorker::parse("later 3"), None);
        assert_eq!(FromWorker::parse("later"), None);
        // A reason of several lines stays one message.
        let l = ToWorker::Failed("1".into(), "a\nactive\n".into()).line();
        assert_eq!(l.matches('\n').count(), 1);
    }
}
