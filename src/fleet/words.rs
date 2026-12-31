//! What the owner typed in a session, as the machine it runs on sends it to the fleet server for an
//! assistant's list ([`super::list`]): only of sessions that the server named in its answer to a
//! report ([`Wanted`]), and only what a person typed as far as their conversation says
//! ([`super::claude::typed`]). What pooltime or another session put there the server tells apart
//! ([`super::server::lists`]).

use serde::{Deserialize, Serialize};

/// `POST` of [`Heard`], with a machine's token.
pub const PATH: &str = "/fleet/v1/words";
/// The most rows of one post, and roughly the most text (bytes).
pub const MAX_ROWS: usize = 200;
pub const MAX_BYTES: usize = 256 * 1024;
/// The most text of one row, and the most that a post can be.
pub const MAX_RAW: usize = 1 << 20;
pub const BODY_LIMIT: usize = 16 << 20;

/// A session whose words a list wants.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wanted {
    pub session: String,
    pub list: String,
    /// Only what was typed since then (Unix ms).
    pub since: u64,
}

/// How a session came to be, for the words it starts with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// A session started it.
    Session,
    /// No session did.
    Nobody,
    #[default]
    #[serde(other)]
    Unknown,
}

/// Something typed in a session, credentials masked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Typed {
    /// The id of its row, the same in every copy of the conversation; of the call, for the answer to a
    /// question dialog.
    pub id: String,
    /// Unix ms.
    pub at: u64,
    /// As its row has it, with what others wrote in it: the server takes that out.
    pub text: String,
    /// The pictures with it, which stay where they are.
    #[serde(skip_serializing_if = "is_zero")]
    pub pictures: u32,
    /// The questions of the dialog that it answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    /// Some of it is a choice that the session wrote.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub picked: bool,
    /// It answers a question dialog, which may have gone by this id before its call was written.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dialog: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stood_in: Option<String>,
    /// It is what a background session was started with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<Start>,
}

/// What was typed in one session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Heard {
    pub session: String,
    /// The machine's clock (Unix ms), which may be off.
    pub now: u64,
    pub typed: Vec<Typed>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}
