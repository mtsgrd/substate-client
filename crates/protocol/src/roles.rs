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
    /// What the role is for, in one line, for people reading the dashboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does: Option<String>,
}

/// The longest line on what a role is for, in characters.
const MAX_DOES: usize = 100;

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
        if let Some(does) = &self.does
            && (does.trim().is_empty() || !crate::keys::one_line(does, MAX_DOES))
        {
            return Err("a role's does is one line of up to 100 characters");
        }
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
    /// The key it works on, while it listens.
    pub work: Option<String>,
}

/// A key the role takes that needs no work now, and since when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub key: String,
    /// `label` of what it holds.
    pub status: String,
    pub at: u64,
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
    /// The key that has waited longest.
    pub next: Option<String>,
    /// The latest result. A role that takes any value has none.
    pub last: Option<Outcome>,
    pub members: Vec<Member>,
}

#[cfg(test)]
fn on(key: &str) -> Selector {
    let (key, is, does) = (key.into(), None, None);
    Selector { key, is, does }
}

#[test]
fn role_keys_are_bounded_by_segments() {
    for (role, key, matches) in [
        ("alert/*/19/**", "alert/sentry/19/42", true),
        ("alert/*/19/**", "alert/custom/19/a/b", true),
        ("alert/*/19/**", "alert/custom/190/a", false),
        ("alert/*/19/**", "alert/custom/19", false),
        ("**", "alert/custom/19", true),
    ] {
        assert_eq!(on(role).matches(key), matches, "{role} {key}");
    }
}

#[test]
fn a_role_can_cover_every_key_and_no_part_of_a_segment() {
    let valid = ["alert/*/19/**", "**"].map(|key| (key, true));
    let bad = ["x/**/z", "x/*z", "/abc", "x//", "x/"].map(|key| (key, false));
    for (key, valid) in valid.into_iter().chain(bad) {
        assert_eq!(on(key).validate().is_ok(), valid, "{key}");
    }
}

#[test]
fn what_a_role_is_for_is_one_short_line() {
    let mut role = on("review/code/**");
    for (does, valid) in [
        ("Reviews each branch's code", true),
        (" ", false),
        ("Two\nlines", false),
        (&"x".repeat(MAX_DOES + 1), false),
    ] {
        role.does = Some(does.into());
        assert_eq!(role.validate().is_ok(), valid, "{does}");
    }
}

#[test]
fn the_value_a_role_waits_for_is_compared_as_json() {
    let mut when = on("alert/**");
    when.is = Some(serde_json::json!({"state": "red"}));
    let takes = [serde_json::json!({"state": "red"}), "red".into()].map(|value| when.takes(&value));
    assert_eq!(takes, [true, false]);
}
