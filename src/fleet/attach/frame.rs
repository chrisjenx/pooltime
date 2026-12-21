//! Control frames of an attach stream: text frames are JSON [`Control`] messages, binary frames
//! are raw terminal bytes in both directions.

use serde::{Deserialize, Serialize};

/// What a peer sends as a text frame. `t` names the kind; one a peer does not know is
/// [`Control::Other`] so newer peers can add kinds without breaking older ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Control {
    /// View to agent, exactly once and first: open `session` in a PTY of this size.
    Start {
        session: String,
        cols: u16,
        rows: u16,
        term: String,
        /// `truecolor` when the view's terminal says so (its `COLORTERM`); anything else is
        /// ignored.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        colorterm: Option<String>,
        /// The view's `TERM_PROGRAM` and `TERM_PROGRAM_VERSION`, when plain ([`plain_word`]):
        /// Claude Code tells Shift+Enter from Enter only in a terminal it knows by name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        term_program: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        term_program_version: Option<String>,
    },
    /// View to agent: the view's terminal was resized.
    Size { cols: u16, rows: u16 },
    /// Agent to view: `claude attach` ended by itself with this code (its session ended, or it
    /// was left), so the view goes back to its list. Never sent for one the agent hung up
    /// (before it restarts, say): that stream just closes, and the view opens the session again
    /// as after any lost link. An older agent did send one then; a view takes a code saying a
    /// hangup or kill signal ended it (129, 137, 143) as a lost link too.
    Exit { code: i32 },
    /// Either way: the stream cannot go on, for this reason.
    Error { message: String },
    #[serde(other)]
    Other,
}

impl Control {
    pub fn to_text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Option<Control> {
        serde_json::from_str(text).ok()
    }
}

/// The terminal type the peer's `TERM` is passed on as when it is plain ([`plain_word`]), else
/// `xterm-256color`.
pub fn plain_term(t: &str) -> &str {
    plain_word(t).unwrap_or("xterm-256color")
}

/// `t` when it is plain (`[A-Za-z0-9._+-]`, 1 to 64): a value from the peer's environment
/// that may be passed on into a child's.
pub fn plain_word(t: &str) -> Option<&str> {
    let plain = !t.is_empty()
        && t.len() <= 64
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'));
    plain.then_some(t)
}

/// Whether `s` is a session id as Claude Code makes them (`[A-Za-z0-9-]`, 1 to 64): it ends up
/// in an argv and must never be able to be anything else.
pub fn plain_session_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_json_shapes() {
        let start = Control::Start {
            session: "abc-1".into(),
            cols: 100,
            rows: 30,
            term: "xterm-256color".into(),
            colorterm: None,
            term_program: None,
            term_program_version: None,
        };
        assert_eq!(
            start.to_text(),
            r#"{"t":"start","session":"abc-1","cols":100,"rows":30,"term":"xterm-256color"}"#
        );
        let truecolor = Control::Start {
            session: "abc-1".into(),
            cols: 100,
            rows: 30,
            term: "xterm-256color".into(),
            colorterm: Some("truecolor".into()),
            term_program: None,
            term_program_version: None,
        };
        assert_eq!(
            truecolor.to_text(),
            r#"{"t":"start","session":"abc-1","cols":100,"rows":30,"term":"xterm-256color","colorterm":"truecolor"}"#
        );
        assert_eq!(Control::parse(&truecolor.to_text()), Some(truecolor));
        let named = Control::Start {
            session: "abc-1".into(),
            cols: 100,
            rows: 30,
            term: "xterm-256color".into(),
            colorterm: None,
            term_program: Some("iTerm.app".into()),
            term_program_version: Some("3.7.9".into()),
        };
        assert_eq!(
            named.to_text(),
            r#"{"t":"start","session":"abc-1","cols":100,"rows":30,"term":"xterm-256color","term_program":"iTerm.app","term_program_version":"3.7.9"}"#
        );
        assert_eq!(Control::parse(&named.to_text()), Some(named));
        assert_eq!(
            Control::Size { cols: 80, rows: 24 }.to_text(),
            r#"{"t":"size","cols":80,"rows":24}"#
        );
        assert_eq!(
            Control::Exit { code: 3 }.to_text(),
            r#"{"t":"exit","code":3}"#
        );
        assert_eq!(
            Control::Error {
                message: "gone".into()
            }
            .to_text(),
            r#"{"t":"error","message":"gone"}"#
        );
        for c in [
            start,
            Control::Size { cols: 1, rows: 2 },
            Control::Exit { code: -1 },
            Control::Error {
                message: "x".into(),
            },
        ] {
            assert_eq!(Control::parse(&c.to_text()), Some(c));
        }
    }

    #[test]
    fn unknown_t_is_other() {
        assert_eq!(
            Control::parse(r#"{"t":"ping","extra":1}"#),
            Some(Control::Other)
        );
        assert_eq!(Control::parse("not json"), None);
    }

    #[test]
    fn plain_term_falls_back() {
        assert_eq!(plain_term("screen-256color"), "screen-256color");
        assert_eq!(plain_term("xterm-kitty"), "xterm-kitty");
        assert_eq!(plain_term("xterm;rm"), "xterm-256color");
        assert_eq!(plain_term(""), "xterm-256color");
        assert_eq!(plain_term(&"a".repeat(64)), "a".repeat(64));
        assert_eq!(plain_term(&"a".repeat(65)), "xterm-256color");
        assert_eq!(plain_word("iTerm.app"), Some("iTerm.app"));
        assert_eq!(
            plain_word("20240203-110809-5046fc22"),
            Some("20240203-110809-5046fc22")
        );
        for bad in ["", "a b", "x;rm", "\x1b[c", &"a".repeat(65)] {
            assert_eq!(plain_word(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn session_id_must_be_plain() {
        assert!(plain_session_id("0a1b2c3d-4e5f"));
        assert!(plain_session_id(&"a".repeat(64)));
        for bad in ["../x", "a b", "", &"a".repeat(65)] {
            assert!(!plain_session_id(bad), "{bad:?}");
        }
    }
}
