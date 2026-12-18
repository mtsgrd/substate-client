//! An optional, unauthenticated product counter. Never accepts command
//! arguments, account identities, error strings or local diagnostic events.
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/analytics";

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Login,
    Start,
    Read,
    Wait,
    End,
}

impl Command {
    /// Whether a completion of this command is counted. `read` and `wait`
    /// run constantly in a session and say nothing an install's `start`
    /// does not. Older clients still send them, so they stay on the wire
    /// and the relay drops them.
    #[must_use]
    pub const fn counted(self) -> bool {
        matches!(self, Self::Login | Self::Start | Self::End)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub command: Command,
    pub success: bool,
    /// A random value the client makes once for its private home, so that
    /// counts from one install can be told from another's. It names no
    /// account, machine or repository. Older clients send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<[u8; 16]>,
}
