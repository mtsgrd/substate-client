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

/// Where a paired computer says what it is called, after a login and whenever
/// its daemon starts. Its owner sees the name in the list they revoke from.
pub const NAME: &str = "/pair/name";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Computer {
    pub name: String,
}

impl Computer {
    /// The first label of a hostname. The rest names a network.
    #[must_use]
    pub fn from_hostname(host: &str) -> Option<Self> {
        let name = host.split('.').next()?.to_owned();
        let computer = Self { name };
        (computer.validate().is_ok() && computer.name != "localhost").then_some(computer)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        let safe = |c: u8| c.is_ascii_alphanumeric() || b"-_".contains(&c);
        if self.name.is_empty() || self.name.len() > 63 || !self.name.bytes().all(safe) {
            return Err("expected one label of a hostname");
        }
        Ok(())
    }
}

/// A cloud container has no one to approve a code. It swaps a setup key for
/// a short-lived token of its own, then renews that token without the key.
pub const CLOUD: &str = "/pair/cloud";
pub const RENEW: &str = "/pair/renew";
/// The setup key's own header. A proxy outside the container can add it to
/// every request to this host.
pub const KEY: &str = "substate-key";
/// The run's token, which has a header of its own too: a proxy that adds the
/// key, such as Claude's, takes Authorization off what the container sends.
pub const TOKEN: &str = "substate-token";

/// Names the container's run. The same key and run are the same machine.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudRun {
    pub run: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Renew {}

#[derive(Serialize, Deserialize)]
pub struct CloudGrant {
    pub token: String,
    /// Seconds until the token can only be renewed.
    pub expires_in: u64,
    /// Seconds until renewing it takes the setup key again.
    pub renewable_for: u64,
}

#[cfg(test)]
mod tests {
    use super::Computer;

    #[test]
    fn a_computer_is_named_by_its_hostname_without_the_network() {
        let name = |host: &str| Computer::from_hostname(host).map(|c| c.name);
        assert_eq!(name("studio.local").as_deref(), Some("studio"));
        assert_eq!(name("build_7.corp.example").as_deref(), Some("build_7"));
        for unusable in ["", ".local", "localhost", "a b", "é", &"a".repeat(64)] {
            assert_eq!(name(unusable), None);
        }
    }
}
