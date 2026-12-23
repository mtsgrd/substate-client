//! A role is a key in the store naming what it waits on. One listening
//! session gets each piece of work. Instructions stay with the agent.
use crate::keys::Json;
use serde::{Deserialize, Serialize};

/// What a role waits on: the value of the key `substate/roles/NAME`, which
/// people set like any other. A pattern, and optionally the value its keys
/// must hold, compared as JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is: Option<Json>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// This session's work for the role: what it holds, else the next free
    /// piece. None when there is nothing to do.
    Watch,
    /// Hand back what this session holds, for another session to take.
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub key: String,
    pub value: Json,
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

/// The key that defines the role.
#[must_use]
pub fn key(name: &str) -> String {
    crate::keys::built_in_key(crate::keys::ROLES, name)
}

impl Action {
    /// A role's name is one part of its key.
    pub fn validate(&self, name: &str) -> Result<(), &'static str> {
        if crate::state::source_id(name) {
            Ok(())
        } else {
            Err("invalid role name")
        }
    }
}

impl Selector {
    pub fn validate(&self) -> Result<(), &'static str> {
        crate::keys::validate_pattern(&self.key).map_err(|_| "invalid role key")?;
        match &self.is {
            Some(Json::Null) => Err("a role's is cannot be null"),
            Some(value) => crate::keys::validate_value(value),
            None => Ok(()),
        }
    }

    #[must_use]
    pub fn matches(&self, key: &str) -> bool {
        crate::keys::watches(&self.key, key)
    }

    /// Whether a key's value is work for the role.
    #[must_use]
    pub fn takes(&self, value: &Json) -> bool {
        !value.is_null() && self.is.as_ref().is_none_or(|is| is == value)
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

#[test]
fn role_keys_are_bounded_by_segments() {
    let mut when = Selector {
        key: "alert/*/19/**".into(),
        is: None,
    };
    assert!(when.validate().is_ok());
    assert!(when.matches("alert/sentry/19/42"));
    assert!(when.matches("alert/custom/19/a/b"));
    assert!(!when.matches("alert/custom/190/a"));
    assert!(!when.matches("alert/custom/19"));
    // The value it waits for is compared as JSON.
    when.is = Some(serde_json::json!({"state": "red"}));
    assert!(when.takes(&serde_json::json!({"state": "red"})));
    assert!(!when.takes(&serde_json::json!("red")));
    // A role can cover every key.
    when.key = "**".into();
    assert!(when.validate().is_ok() && when.matches("alert/custom/19"));
    for bad in ["x/**/z", "x/*z", "/abc", "x//", "x/"] {
        when.key = bad.into();
        assert!(when.validate().is_err());
    }
}
