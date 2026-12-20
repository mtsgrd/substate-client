//! Pair a CLI with a browser account. Deliberately omit Debug on secrets.
use serde::{Deserialize, Serialize};

pub const SNAPSHOTS: &str = "/pair/snapshots";
pub const STREAM: &str = "/pair/events";
pub const EXCHANGE: &str = "/pair/exchange";

/// The public route carries the session in the body, outside access logs.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    pub session: crate::SessionId,
    pub frame: crate::wire::Frame<crate::wire::Request>,
}

pub const START: &str = "/pair/start";
pub const POLL: &str = "/pair/poll";
pub const APPROVE: &str = "/host/api/pair";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {}

/// A login request that requires an explicit repository choice, even
/// when no safe remote label is available.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryStart {
    #[serde(default)]
    pub choose_repository: bool,
    /// A display suggestion only. The approving owner chooses the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_name: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Challenge {
    pub device_code: String,
    pub user_code: String,
    /// Seconds until the request expires.
    pub expires_in: u64,
    /// Minimum seconds between attempts.
    pub interval: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Poll {
    pub device_code: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approve {
    pub user_code: String,
}

#[derive(Serialize, Deserialize)]
pub struct Grant {
    pub token: String,
}
