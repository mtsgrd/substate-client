//! An optional, unauthenticated product counter. Never accepts command
//! arguments, account names or IDs, error strings or local diagnostic events.
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/analytics";

/// Where a paired machine asks for its account's counting value. The only
/// analytics route that takes a credential, and it counts nothing.
pub const ACCOUNT: &str = "/pair/analytics";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {}

/// A value the service derives from an account's private workspace value,
/// one way, so that a person's browsers and installs count as one. It is
/// no credential and cannot be turned back into the account.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Account {
    pub value: [u8; 16],
}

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
    /// and the relay drops them. `COUNTED` in `substate/analytics/dashboards.py`
    /// is a copy of this list, which Python cannot read: change both.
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
    /// The [`Account`] value once the install has it. Until then a random
    /// value the client makes once for its private home, so that counts
    /// from one install can be told from another's. Neither names an
    /// account, machine or repository. Older clients send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<[u8; 16]>,
}
