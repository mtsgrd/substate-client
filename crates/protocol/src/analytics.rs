//! An optional, unauthenticated product counter. Never accepts command
//! arguments, identities, error strings or local diagnostic events.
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

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub command: Command,
    pub success: bool,
}
