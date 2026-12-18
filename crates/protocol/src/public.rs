//! Public coordination is a separate, opt-in projection. Never send a
//! WorkingSet, a private signal, or a participant list across this boundary.
use crate::{Lines, SessionId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ENDPOINT: &str = "/api/public";
pub const PRECEDENCE_SECONDS: u64 = 120;

pub type Files = BTreeMap<String, Option<Vec<Lines>>>;

/// The target is the caller's own registered worktree. The server verifies
/// ownership and resolves its fork, upstream and current report independently.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub session: SessionId,
    pub operation: Operation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Status,
    Preview,
    Join { ticket: String, identify: bool },
    Leave,
    Mute { handle: String },
    Report { handle: String },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Off,
    Preview,
    Sharing,
    Unverified,
    Limited,
    Expired,
    Stale,
}

/// Only returned to the owner of the selected worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub state: State,
    pub upstream: Option<String>,
    pub fork: Option<String>,
    /// On preview this is the available verified label. While sharing it
    /// is the label the owner has explicitly chosen to disclose.
    pub identity: Option<String>,
    pub ticket: Option<String>,
    pub files: Files,
    pub matches: Vec<Overlap>,
    pub expires_in: u64,
}

/// Never a lock or an instruction to stop. A public match can only
/// describe an intersection with the recipient's own reported work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overlap {
    /// Opaque capability for muting or reporting a current match.
    pub handle: String,
    pub label: Option<String>,
    pub path: String,
    pub lines: Option<Lines>,
    pub order: Order,
    pub expires_in: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    YouFirst,
    OtherFirst,
    Uncertain,
}
