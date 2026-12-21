//! Public source-scoped records. Identity comes from a grant, never a body.
mod value;
use crate::{checks, keys};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_BODY: usize = 32 * 1024;
pub const READ: &str = "/v1/state/read";
pub const WATCH: &str = "/v1/state/watch";
pub const WRITE: &str = "/v1/state/write";
pub const BINDINGS: &str = "/v1/state/bindings";

pub fn source_id(id: &str) -> bool {
    id.len() <= 64
        && id.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && b"_-".contains(&b))
        })
        && !id.is_empty()
}

#[derive(Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Read {
    Key { key: String, from: String },
    Checks { view: CheckView, commit: String },
}

#[derive(Deserialize, Serialize)]
pub enum CheckView {
    #[serde(rename = "checks/v1")]
    Checks,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Write {
    pub key: String,
    pub id: String,
    pub if_version: u64,
    #[serde(
        default,
        deserialize_with = "value::decode",
        skip_serializing_if = "Value::is_null"
    )]
    pub value: Value,
    #[serde(default)]
    pub remove: bool,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<Signal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Signal {
    pub state: String,
    pub level: Level,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub status: checks::Status,
    pub attempt: u64,
}

impl Write {
    pub fn check(&self) -> Result<Option<Check>, &'static str> {
        if self.kind.as_deref() != Some("check/v1") {
            return Ok(None);
        }
        let check: Check =
            serde_json::from_value(self.value.clone()).map_err(|_| "invalid check")?;
        let commit = self
            .evidence
            .as_ref()
            .and_then(|e| e.commit.as_deref())
            .ok_or("missing commit")?;
        if self.key != format!("check/{commit}/{}", check.name)
            || check.name.is_empty()
            || check.name.contains('/')
            || check.attempt == 0
        {
            return Err("invalid check subject");
        }
        Ok(Some(check))
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        keys::named_key(&self.key)?;
        if self.id.is_empty()
            || self.id.len() > 128
            || !self.id.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("invalid write id");
        }
        if self.remove {
            return if self.value.is_null()
                && self.kind.is_none()
                && self.evidence.is_none()
                && self.signal.is_none()
                && self.expires_at.is_none()
            {
                Ok(())
            } else {
                Err("delete carries data")
            };
        }
        if self.value.is_null() {
            return Err("use delete instead of null");
        }
        keys::validate_value(&self.value)?;
        if let Some(kind) = &self.kind {
            keys::validate_key(kind)?;
        }
        if let Some(e) = &self.evidence {
            if let Some(commit) = &e.commit {
                checks::validate_commit(commit)?;
            }
            keys::validate_detail(e.title.as_deref())?;
            keys::validate_detail(e.branch.as_deref())?;
            if e.title.as_ref().is_some_and(|s| s.len() > 200)
                || e.paths.len() > 64
                || e.paths.iter().any(|path| {
                    path.len() > 1024
                        || path.contains(['\\', ':'])
                        || path.contains(char::is_control)
                        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
                })
            {
                return Err("invalid evidence");
            }
        }
        if self.signal.as_ref().is_some_and(|s| !source_id(&s.state)) {
            return Err("invalid signal");
        }
        self.check()?;
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub key: String,
    #[serde(default)]
    pub signals: bool,
    #[serde(default)]
    pub checks: bool,
    #[serde(default)]
    pub evidence: bool,
    pub link_origin: Option<String>,
}

impl Policy {
    pub fn permits(&self, key: &str) -> bool {
        if self.key.ends_with('/') {
            key.starts_with(&self.key)
        } else {
            key == self.key
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Management {
    Connect,
    Inspect,
    Dependencies {
        connection: String,
    },
    Disconnect {
        connection: String,
    },
    Detach {
        connection: String,
        source: String,
    },
    Create {
        source: String,
        policy: Policy,
        connection: Option<String>,
    },
    Grant {
        source: String,
        access: Access,
    },
    Revoke {
        source: String,
        grant: Option<String>,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Publish,
    Signed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_keys_and_delimited_prefixes() {
        let policy: Policy = serde_json::from_value(json!({"key":"alert/sentry/19/"})).unwrap();
        assert!(policy.permits("alert/sentry/19/42"));
        assert!(!policy.permits("alert/sentry/190/42"));
        assert!(source_id("sentry_login"));
        assert!(!source_id("_other"));
    }

    #[test]
    fn no_impersonation_invalid_values_or_protected_keys() {
        for payload in [
            r#"{"key":"a","value":false,"ifVersion":0,"id":"x","from":"elsewhere"}"#,
            r#"{"key":"a","key":"b","value":3,"ifVersion":0,"id":"x"}"#,
            r#"{"key":"a","value":[{"n":1,"\u006e":2}],"ifVersion":0,"id":"x"}"#,
            r#"{"key":"work/mine","value":3,"ifVersion":0,"id":"x"}"#,
            r#"{"key":"lab","value":null,"ifVersion":0,"id":"x"}"#,
            r#"{"key":"lab","value":3,"ifVersion":0,"id":"x","remove":true}"#,
            r#"{"key":"lab","value":3,"ifVersion":0,"id":"x","evidence":{"paths":["../bad"]}}"#,
        ] {
            assert!(!serde_json::from_str::<Write>(payload).is_ok_and(|w| w.validate().is_ok()));
        }
    }
}
