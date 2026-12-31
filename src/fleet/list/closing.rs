//! A question dialog of a session's that the assistant closed as no longer needed: as the fleet server
//! keeps it and the list's page shows it.

use serde::{Deserialize, Serialize};

/// A question dialog that the assistant closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closing {
    pub session: String,
    /// The session's name then.
    pub name: String,
    /// The id of its call.
    pub dialog: String,
    /// What it asked.
    pub asked: String,
    pub why: String,
    pub at: u64,
    /// The session went on. Without that nobody confirmed it.
    pub sure: bool,
}
