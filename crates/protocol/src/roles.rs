//! A role selects current evidence. Instructions stay on the agent's machine.
use crate::routing::{Operation, Rule};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub key: String,
    pub source: Option<String>,
    pub equals: Option<String>,
    pub default_branch: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Join { when: Selector },
    Leave,
    Members,
    Claim { when: Selector },
    Watch { when: Selector },
    Renew { token: i64 },
    Complete { token: i64 },
    Release { token: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    pub key: String,
    pub source: Option<String>,
    pub value: String,
    pub commit: Option<String>,
    pub position: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    pub evidence: Evidence,
    pub token: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub coverage: Vec<Coverage>,
    pub assignment: Option<Box<Assignment>>,
}

impl Action {
    pub fn validate(&self, name: &str) -> Result<(), &'static str> {
        if !crate::state::source_id(name) {
            return Err("invalid role name");
        }
        match self {
            Self::Join { when } | Self::Claim { when } | Self::Watch { when } => {
                if when
                    .equals
                    .as_ref()
                    .is_some_and(|v| v.is_empty() || v.len() > 256 || v.contains(char::is_control))
                {
                    return Err("invalid role value");
                }
                if when.default_branch.is_some()
                    && (when.source.is_some() || !when.key.starts_with("branch/"))
                {
                    return Err("default_branch requires a native branch key");
                }
                Operation::Set {
                    rule: when.rule(),
                    enabled: true,
                }
                .validate()
            }
            Self::Renew { token } | Self::Complete { token } | Self::Release { token }
                if *token <= 0 =>
            {
                Err("invalid role token")
            }
            _ => Ok(()),
        }
    }
}
impl Selector {
    pub fn rule(&self) -> Rule {
        Rule {
            source: self.source.clone().unwrap_or_else(|| "native".into()),
            pattern: self.key.clone(),
            mute: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub role: String,
    pub minimum: u16,
    pub when: Selector,
}

pub fn validate_targets(targets: &[Target]) -> Result<(), &'static str> {
    if targets.len() > 64 {
        return Err("too many coverage targets");
    }
    let mut names = std::collections::BTreeSet::new();
    for target in targets {
        if !(1..=64).contains(&target.minimum) || !names.insert(&target.role) {
            return Err("expected unique roles with minimum between 1 and 64");
        }
        Action::Join {
            when: target.when.clone(),
        }
        .validate(&target.role)?;
    }
    Ok(())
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    pub role: Option<String>,
    pub when: Selector,
    pub minimum: u16,
    pub active: usize,
    pub members: Vec<Member>,
}
