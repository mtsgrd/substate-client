//! Pair a CLI with a browser account. Deliberately omit Debug on secrets.
use serde::{Deserialize, Serialize};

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
