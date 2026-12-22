//! Role requests.
use serde::{Deserialize, Serialize};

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preferences {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<crate::roles::Reply>,
}
