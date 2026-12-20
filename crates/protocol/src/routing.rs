//! Personal integration preferences and the explanation recorded at publication.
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub source: String,
    pub pattern: String,
    pub mute: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    List,
    Coverage {
        apply: Option<Vec<crate::roles::Target>>,
    },
    Role {
        name: String,
        #[serde(rename = "request")]
        action: crate::roles::Action,
    },
    Set {
        rule: Rule,
        enabled: bool,
    },
    Why {
        source: String,
        key: String,
    },
}

fn validate_source(source: &str) -> Result<(), &'static str> {
    if !crate::state::source_id(source) {
        return Err("invalid source ID");
    }
    Ok(())
}

impl Operation {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Coverage { apply } => {
                crate::roles::validate_targets(apply.as_deref().unwrap_or_default())
            }
            Self::Role { name, action } => action.validate(name),
            Self::List => Ok(()),
            Self::Why { source, key } => {
                validate_source(source)?;
                crate::keys::validate_key(key)
            }
            Self::Set { rule, .. } => {
                validate_source(&rule.source)?;
                let pattern = &rule.pattern;
                if pattern.len() > 200 || pattern == "**" {
                    return Err("invalid integration pattern");
                }
                let mut parts = pattern.split('/').peekable();
                while let Some(part) = parts.next() {
                    if part != "*" && !(part == "**" && parts.peek().is_none()) {
                        crate::keys::validate_key(part)?;
                    }
                }
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Asked,
    Yours,
    Touching,
    Muted,
    Repeat,
    Silent,
    NoMatch,
}

impl Decision {
    pub fn wakes(self) -> bool {
        matches!(self, Self::Asked | Self::Yours)
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Asked => "Asked · You are waiting for this report.",
            Self::Yours => "Yours · This revision matches your branch and HEAD.",
            Self::Touching => "Touching · You are editing a reported path. Note only.",
            Self::Muted => "Muted · Your mute takes precedence.",
            Self::Repeat => "Unchanged signal · No new wake.",
            Self::Silent => "No approved signal · No wake.",
            Self::NoMatch => "No matching watch, revision or path.",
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
pub struct Explanation {
    pub version: u64,
    pub position: u64,
    pub actual: Option<Decision>,
    pub preview: Decision,
    pub unclaimed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    pub rules: Vec<Rule>,
    pub why: Option<Explanation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<crate::roles::Reply>,
}
