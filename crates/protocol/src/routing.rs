//! Integration reports, whom each one wakes, and role requests.
use serde::{Deserialize, Serialize};

/// Constructed only after the binding has authorised each of these fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub source: String,
    pub key: String,
    pub version: u64,
    pub value: serde_json::Value,
    pub signal: Option<String>,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub paths: Vec<String>,
    pub expires_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Role {
        name: String,
        #[serde(rename = "request")]
        action: crate::roles::Action,
    },
}

impl Operation {
    pub fn validate(&self) -> Result<(), &'static str> {
        let Self::Role { name, action } = self;
        action.validate(name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Yours,
    Repeat,
    Silent,
    // Decisions stored before 21 Dec 2026 can say a session was touching
    // a reported path; paths no longer pick anyone.
    #[serde(alias = "touching")]
    NoMatch,
}

impl Decision {
    pub fn wakes(self) -> bool {
        self == Self::Yours
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Yours => "Yours · This revision matches your branch and HEAD.",
            Self::Repeat => "Unchanged signal · No new wake.",
            Self::Silent => "No approved signal · No wake.",
            Self::NoMatch => "No matching revision.",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub position: u64,
    pub source: String,
    pub key: String,
    pub reason: Decision,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<crate::roles::Reply>,
}
