//! A role is a key in the store naming what it waits on. One listening
//! session gets each piece of work. Instructions stay with the agent.
use serde::{Deserialize, Serialize};

/// The key a role waits on, and optionally the value it waits for.
// Stored selectors from before 0.5.0 also carry `default_branch`, so
// unknown fields are ignored rather than refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selector {
    pub key: String,
    pub equals: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Define or replace the role in the store. None removes it.
    Define { when: Option<Selector> },
    /// This session's work for the role: what it holds, else the next free
    /// piece. None when there is nothing to do.
    Watch,
    /// Hand back what this session holds, for another session to take.
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub key: String,
    pub value: String,
    pub commit: Option<String>,
    pub position: u64,
}

/// One piece of work: it lasts while the key holds the value it was given for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    pub evidence: Evidence,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub assignment: Option<Box<Assignment>>,
}

/// A name `substate role` does not take as a role, since it is a verb there.
pub const RESERVED_NAMES: [&str; 1] = ["release"];

impl Action {
    pub fn validate(&self, name: &str) -> Result<(), &'static str> {
        if !crate::state::source_id(name) || RESERVED_NAMES.contains(&name) {
            return Err("invalid role name");
        }
        match self {
            Self::Define { when: Some(when) } => when.validate(),
            _ => Ok(()),
        }
    }
}
impl Selector {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self
            .equals
            .as_ref()
            .is_some_and(|v| v.is_empty() || v.len() > 256 || v.contains(char::is_control))
        {
            return Err("invalid role value");
        }
        let pattern = &self.key;
        if pattern.len() > 200 || pattern == "**" {
            return Err("invalid role key");
        }
        let mut parts = pattern.split('/').peekable();
        while let Some(part) = parts.next() {
            if part != "*" && !(part == "**" && parts.peek().is_none()) {
                crate::keys::validate_key(part)?;
            }
        }
        Ok(())
    }

    /// A `*` matches one segment, and a trailing `**` everything below.
    #[must_use]
    pub fn matches(&self, key: &str) -> bool {
        let mut segments = key.split('/');
        for pattern in self.key.split('/') {
            let Some(segment) = segments.next() else {
                return false;
            };
            match pattern {
                "**" => return true,
                "*" => (),
                _ if pattern != segment => return false,
                _ => (),
            }
        }
        segments.next().is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Presence {
    Watching,
    Working,
    Away,
    Offline,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub session: String,
    pub state: Presence,
    pub last_seen: Option<i64>,
}

/// A role on the dashboard: who listens for it now, and how much of its
/// work no listening session holds. Waiting work with no one listening is
/// the alarm.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub role: String,
    pub when: Selector,
    pub active: usize,
    pub waiting: usize,
    pub members: Vec<Member>,
}
