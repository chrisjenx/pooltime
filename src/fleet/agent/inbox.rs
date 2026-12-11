//! Which commands the agent has received: the ids its next poll acks, and a bounded memory of ids
//! already taken so a command the server hands out again (its ack was lost) never runs twice.

use std::collections::{HashSet, VecDeque};

use crate::fleet::proto::QueuedCommand;

/// Ids remembered for dedup. The server stops re-sending a command after a few polls, so this
/// only has to outlast those.
const SEEN_MAX: usize = 1024;

#[derive(Default)]
pub struct Inbox {
    /// Received since the last poll that reached the server; sent with the next one.
    acks: Vec<String>,
    seen: HashSet<String>,
    order: VecDeque<String>,
}

impl Inbox {
    /// The poll's query: `wait`, and the ids to ack (its presence asks for acked delivery).
    pub fn query(&self, wait: u64) -> String {
        format!("wait={wait}&ack={}", self.acks.join(","))
    }

    /// A poll answered with `cmds`; `server_acks` when the server tracks acks (its answer had
    /// the acks header). Returns the commands to run: those not seen before. An older server
    /// hands each command out once, so everything it sends runs.
    pub fn accept(&mut self, cmds: Vec<QueuedCommand>, server_acks: bool) -> Vec<QueuedCommand> {
        // This poll carried the pending acks, and it reached the server.
        self.acks.clear();
        if !server_acks {
            return cmds;
        }
        cmds.into_iter()
            .filter(|c| {
                // Ack again even a repeat: the server sent it because the first ack was lost.
                self.acks.push(c.id.clone());
                self.remember(&c.id)
            })
            .collect()
    }

    /// True the first time `id` is seen.
    fn remember(&mut self, id: &str) -> bool {
        if !self.seen.insert(id.to_owned()) {
            return false;
        }
        self.order.push_back(id.to_owned());
        if self.order.len() > SEEN_MAX {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::Command;

    fn cmd(id: &str) -> QueuedCommand {
        QueuedCommand {
            id: id.into(),
            command: Command::Stop {
                session_id: "s".into(),
            },
        }
    }

    fn ids(cmds: &[QueuedCommand]) -> Vec<&str> {
        cmds.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn received_commands_are_acked_on_the_next_poll_only() {
        let mut inbox = Inbox::default();
        assert_eq!(inbox.query(25), "wait=25&ack=");
        let run = inbox.accept(vec![cmd("c1"), cmd("c2")], true);
        assert_eq!(ids(&run), ["c1", "c2"]);
        assert_eq!(inbox.query(25), "wait=25&ack=c1,c2");
        assert!(inbox.accept(vec![], true).is_empty());
        assert_eq!(inbox.query(25), "wait=25&ack=");
    }

    #[test]
    fn a_command_sent_again_is_acked_again_but_not_run_twice() {
        let mut inbox = Inbox::default();
        inbox.accept(vec![cmd("c1")], true);
        // The poll carrying the ack never reached the server (accept isn't called), so the ack
        // stays; the next answer repeats c1.
        assert_eq!(inbox.query(0), "wait=0&ack=c1");
        let run = inbox.accept(vec![cmd("c1"), cmd("c2")], true);
        assert_eq!(ids(&run), ["c2"]);
        assert_eq!(inbox.query(0), "wait=0&ack=c1,c2");
    }

    #[test]
    fn an_old_server_never_dedups() {
        let mut inbox = Inbox::default();
        assert_eq!(inbox.accept(vec![cmd("c1")], false).len(), 1);
        // An old server restarted and reused the id: it is a new command and runs.
        assert_eq!(inbox.accept(vec![cmd("c1")], false).len(), 1);
        assert_eq!(inbox.query(0), "wait=0&ack=");
    }

    #[test]
    fn the_seen_set_is_bounded() {
        let mut inbox = Inbox::default();
        for i in 0..SEEN_MAX + 10 {
            inbox.accept(vec![cmd(&format!("c{i}"))], true);
        }
        assert_eq!(inbox.seen.len(), SEEN_MAX);
        assert_eq!(inbox.order.len(), SEEN_MAX);
        // The oldest were forgotten; recent ones still dedup.
        assert_eq!(inbox.accept(vec![cmd("c0")], true).len(), 1);
        assert!(inbox
            .accept(vec![cmd(&format!("c{}", SEEN_MAX + 9))], true)
            .is_empty());
    }
}
