//! Public source-scoped records. Identity comes from a grant, never a body.
pub mod value;
use crate::{checks, keys};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_BODY: usize = 32 * 1024;
pub const READ: &str = "/v1/state/read";
pub const WATCH: &str = "/v1/state/watch";
pub const WRITE: &str = "/v1/state/write";
pub const BINDINGS: &str = "/v1/state/bindings";
/// A typed record a source reports one check's result as.
pub const CHECK: &str = "check/v1";
/// A typed record a source reports one deploy attempt's outcome as.
pub const ROLLOUT: &str = "rollout/v1";
/// A grant's `linkOrigin` that takes a link from any https origin, checked
/// as a session's link is.
pub const ANY_ORIGIN: &str = "*";
/// The most entries one grant's scope lists.
pub const MAX_SCOPES: usize = 16;
/// The highest attempt a typed record counts to, JSON's largest safe integer.
pub const MAX_ATTEMPT: u64 = 9_007_199_254_740_991;

pub fn source_id(id: &str) -> bool {
    id.len() <= 64
        && id.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && b"_-".contains(&b))
        })
        && !id.is_empty()
}

/// A deploy's environment: lowercase letters, digits, `-`, `_` and `.`.
pub fn valid_environment(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_.".contains(&c))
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
    /// Clear the key by itself this many seconds from now, unless it is
    /// reported again before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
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
    /// The branch's pushed commit the result came from, when `commit` names
    /// another one, as a landing names the commit it landed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub status: checks::Status,
    pub attempt: u64,
}

/// A `rollout/v1` value: how one attempt to deploy the commit its evidence
/// names to `environment` ended. Attempts order one key's reports.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rollout {
    pub status: Outcome,
    pub environment: String,
    pub attempt: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Deployed,
    Failed,
}

impl Rollout {
    /// The rollout a key's value describes, if it is one.
    #[must_use]
    pub fn of(value: &keys::Json) -> Option<Self> {
        Self::deserialize(value).ok()
    }
}

impl Write {
    pub fn check(&self) -> Result<Option<Check>, &'static str> {
        if self.kind.as_deref() != Some(CHECK) {
            return Ok(None);
        }
        let check: Check =
            serde_json::from_value(self.value.clone()).map_err(|_| "invalid check")?;
        let commit = self
            .evidence
            .as_ref()
            .and_then(|e| e.commit.as_deref())
            .ok_or("missing commit")?;
        // check/SOURCE/COMMIT/NAME: each source reports under its own scope.
        let source = self
            .key
            .strip_prefix("check/")
            .and_then(|rest| rest.split_once('/'))
            .map(|(source, _)| source)
            .filter(|source| source_id(source))
            .ok_or("invalid check subject")?;
        if self.key != format!("check/{source}/{commit}/{}", check.name)
            || check.name.is_empty()
            || check.name.contains('/')
            || check.attempt == 0
        {
            return Err("invalid check subject");
        }
        Ok(Some(check))
    }

    pub fn rollout(&self) -> Result<Option<Rollout>, &'static str> {
        if self.kind.as_deref() != Some(ROLLOUT) {
            return Ok(None);
        }
        let rollout = Rollout::of(&self.value).ok_or("invalid rollout")?;
        if self
            .evidence
            .as_ref()
            .and_then(|e| e.commit.as_ref())
            .is_none()
        {
            return Err("missing commit");
        }
        if !valid_environment(&rollout.environment) || !(1..=MAX_ATTEMPT).contains(&rollout.attempt)
        {
            return Err("invalid rollout");
        }
        Ok(Some(rollout))
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        keys::validate_key(&self.key)?;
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
                && self.expires_in.is_none()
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
        keys::validate_expiry(self.expires_in, &self.value)?;
        if let Some(kind) = &self.kind {
            keys::validate_key(kind)?;
        }
        if let Some(e) = &self.evidence {
            for commit in [&e.commit, &e.head].into_iter().flatten() {
                checks::validate_commit(commit)?;
            }
            // A head is the branch's: it says nothing without one.
            if e.head.is_some() && e.branch.is_none() {
                return Err("invalid evidence");
            }
            for text in [&e.title, &e.branch].into_iter().flatten() {
                if !keys::one_line(text, 200) {
                    return Err("a title or a branch is one line of up to 200 characters");
                }
            }
            if e.title.as_ref().is_some_and(|s| s.len() > 200) {
                return Err("invalid evidence");
            }
        }
        if self.signal.as_ref().is_some_and(|s| !source_id(&s.state)) {
            return Err("invalid signal");
        }
        self.check()?;
        self.rollout()?;
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    /// The keys the source alone sets: each one key, or every key under one
    /// as `KEY/**`. A grant stored with one `key` reads as a list of it.
    #[serde(alias = "key", deserialize_with = "one_or_more")]
    pub keys: Vec<String>,
    #[serde(default)]
    pub signals: bool,
    #[serde(default)]
    pub checks: bool,
    #[serde(default)]
    pub evidence: bool,
    pub link_origin: Option<String>,
}

fn one_or_more<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Scope {
        One(String),
        More(Vec<String>),
    }
    Ok(match Scope::deserialize(input)? {
        Scope::One(key) => vec![key],
        Scope::More(keys) => keys,
    })
}

/// Whether two scope entries could name the same key. Each is a key or
/// `KEY/**`, so one covers the other or they're apart.
fn overlaps(a: &str, b: &str) -> bool {
    keys::watches(a, b) || keys::watches(b, a)
}

impl Policy {
    /// A saved grant. Its scope may be from when an entry for every key under
    /// `deploy` was `deploy/`: that reads as `deploy/**`. It's left as saved,
    /// so a server put back to before then still reads it.
    pub fn stored(text: &str) -> serde_json::Result<Self> {
        let mut policy: Self = serde_json::from_str(text)?;
        for scope in &mut policy.keys {
            if scope.ends_with('/') {
                scope.push_str("**");
            }
        }
        Ok(policy)
    }

    pub fn permits(&self, key: &str) -> bool {
        self.keys.iter().any(|scope| keys::watches(scope, key))
    }

    /// Whether this scope and `other` could name the same key.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.keys
            .iter()
            .any(|a| other.keys.iter().any(|b| overlaps(a, b)))
    }

    /// One to [`MAX_SCOPES`] entries, each a key or `KEY/**`, none naming
    /// another's keys.
    pub fn validate_scope(&self) -> Result<(), &'static str> {
        if self.keys.is_empty() || self.keys.len() > MAX_SCOPES {
            return Err("invalid scope");
        }
        for (i, scope) in self.keys.iter().enumerate() {
            let key = scope.strip_suffix("/**").unwrap_or(scope);
            if keys::validate_key(key).is_err()
                || scope.len() > 200
                || self.keys[..i].iter().any(|other| overlaps(other, scope))
            {
                return Err("invalid scope");
            }
        }
        Ok(())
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
    fn a_scope_covers_the_keys_under_it_and_no_others() {
        let policy: Policy = serde_json::from_value(json!({"key":"alert/sentry/19/**"})).unwrap();
        assert!(policy.permits("alert/sentry/19/42"));
        assert!(!policy.permits("alert/sentry/190/42"));
        assert!(source_id("sentry_login"));
        assert!(!source_id("_other"));
    }

    fn scoped(keys: serde_json::Value) -> Policy {
        serde_json::from_value(json!({ "keys": keys })).unwrap()
    }

    #[test]
    fn a_scope_permits_the_keys_it_lists_and_those_under_them() {
        let policy = scoped(json!(["land/**", "master", "master/e2e"]));
        let keys = ["land/topic", "master/e2e", "master/other", "landings"];
        assert_eq!(
            keys.map(|key| policy.permits(key)),
            [true, true, false, false]
        );
    }

    #[test]
    fn scopes_overlap_when_they_share_a_key() {
        let policy = scoped(json!(["land/**", "master", "master/e2e"]));
        for (other, overlap) in [("master/e2e", true), ("deploy/**", false)] {
            let other = scoped(json!([other]));
            assert_eq!(
                [policy.overlaps(&other), other.overlaps(&policy)],
                [overlap; 2]
            );
        }
    }

    #[test]
    fn a_scope_lists_entries_that_name_no_key_twice() {
        let many = |count| json!((0..count).map(|n| format!("k{n}")).collect::<Vec<_>>());
        for (keys, valid) in [
            (json!(["land/**", "master", "master/e2e"]), true),
            (many(MAX_SCOPES), true),
            (many(MAX_SCOPES + 1), false),
            (json!([]), false),
            (json!(["land/**", "land/x"]), false),
            (json!(["land/x/**", "land/**"]), false),
            (json!(["a", "a"]), false),
            (json!(["land/"]), false),
            (json!(["land/*"]), false),
            (json!(["*/x"]), false),
            (json!(["**"]), false),
            (json!(["/**"]), false),
        ] {
            assert_eq!(
                scoped(keys.clone()).validate_scope().is_ok(),
                valid,
                "{keys}"
            );
        }
    }

    #[test]
    fn a_scope_is_one_key_or_a_list_and_never_both() {
        let both = json!({"key": "a", "keys": ["b"]});
        assert!(serde_json::from_value::<Policy>(both).is_err());
    }

    #[test]
    fn a_saved_scope_reads_as_it_meant() {
        let saved = |keys: Value| Policy::stored(&keys.to_string()).unwrap().keys;
        assert_eq!(
            saved(json!({"keys":["land/","master","deploy/**"]})),
            ["land/**", "master", "deploy/**"]
        );
        // One saved with a single key reads as a list of it.
        assert_eq!(
            saved(json!({"key":"alert/sentry/19/"})),
            ["alert/sentry/19/**"]
        );
    }

    #[test]
    fn a_rollout_names_its_revision_environment_and_attempt() {
        let write = |value: Value, evidence: Value| {
            serde_json::from_value::<Write>(json!({"key":"deploy/web","id":"x","ifVersion":0,
                "type":ROLLOUT,"value":value,"evidence":evidence}))
            .unwrap()
            .validate()
        };
        let commit = json!({"commit":"a".repeat(40)});
        let good = json!({"status":"deployed","environment":"production","attempt":3});
        assert!(write(good.clone(), commit.clone()).is_ok());
        assert!(write(good, json!({})).is_err());
        for bad in [
            json!({"status":"running","environment":"production","attempt":3}),
            json!({"status":"failed","environment":"Production","attempt":3}),
            json!({"status":"failed","environment":"production","attempt":0}),
            json!({"status":"failed","environment":"production","attempt":MAX_ATTEMPT + 1}),
            json!({"status":"failed","environment":"production","attempt":3,"extra":1}),
        ] {
            assert!(write(bad.clone(), commit.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_head_belongs_to_a_branch() {
        let write = |evidence: Value| {
            serde_json::from_value::<Write>(
                json!({"key":"land/x","id":"x","ifVersion":0,"value":"landed","evidence":evidence}),
            )
            .unwrap()
            .validate()
        };
        let head = "b".repeat(40);
        assert!(write(json!({"commit":"a".repeat(40),"branch":"x","head":head})).is_ok());
        assert!(write(json!({"commit":"a".repeat(40),"head":head})).is_err());
        assert!(write(json!({"branch":"x","head":"b".repeat(12)})).is_err());
    }

    #[test]
    fn no_impersonation_invalid_values_or_protected_keys() {
        for payload in [
            r#"{"key":"a","value":false,"ifVersion":0,"id":"x","from":"elsewhere"}"#,
            r#"{"key":"a","key":"b","value":3,"ifVersion":0,"id":"x"}"#,
            r#"{"key":"a","value":[{"n":1,"\u006e":2}],"ifVersion":0,"id":"x"}"#,
            r#"{"key":"lab","value":null,"ifVersion":0,"id":"x"}"#,
            r#"{"key":"lab","value":3,"ifVersion":0,"id":"x","remove":true}"#,
            r#"{"key":"lab","value":3,"ifVersion":0,"id":"x","evidence":{"paths":["src/a"]}}"#,
        ] {
            assert!(!serde_json::from_str::<Write>(payload).is_ok_and(|w| w.validate().is_ok()));
        }
    }
}
