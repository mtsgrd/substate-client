//! Shared state. Durations and server timestamps use seconds.
use crate::SessionId;
use serde::{Deserialize, Serialize};

/// How long a role's claim lasts without a renewal.
pub const DEFAULT_TERM: u64 = 20 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    State {
        key: Option<String>,
    },
    /// Any JSON value. Null clears the key and keeps its version.
    Set {
        key: String,
        // A 0.4 client and a webhook's delivery send a word as `status`.
        #[serde(alias = "status")]
        value: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        detail: Option<String>,
        link: Option<String>,
        #[serde(default)]
        paths: Vec<String>,
        if_version: Option<u64>,
    },
    /// Derive `key` from others: true while every one of `all` holds `is`
    /// for the same commit, false otherwise. No `all` removes the rule.
    Rule {
        key: String,
        #[serde(default)]
        all: Vec<String>,
        #[serde(default)]
        is: serde_json::Value,
    },
    Subscribe {
        keys: Vec<String>,
    },
    /// Clients before 0.5.0 send this on a timer. It does nothing.
    Renew,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// What the key holds. A cleared key has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    pub key: String,
    /// `label` of the value.
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub detail: Option<String>,
    pub link: Option<String>,
    pub paths: Vec<String>,
    /// These five are always empty. Clients before 0.5.0 refuse a record
    /// without them, so they are sent until those clients are gone.
    #[serde(default)]
    pub holders: Vec<SessionId>,
    #[serde(default)]
    pub queue: Vec<SessionId>,
    #[serde(default)]
    pub resource_created: bool,
    #[serde(default)]
    pub slots: u32,
    #[serde(default)]
    pub term: u64,
    pub version: u64,
    pub position: u64,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub kind: Writer,
    pub id: String,
    pub at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Writer {
    Session,
    Webhook,
    Service,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub position: u64,
    pub key: String,
    pub status: String,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Changed,
}

/// A webhook's status stays one short lowercase word.
#[must_use]
pub fn status_word(value: &str) -> bool {
    word(value) && value.len() <= 64
}

fn word(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

pub fn validate_key(key: &str) -> Result<(), &'static str> {
    if key.len() > 200 || !key.split('/').all(word) {
        return Err("invalid key");
    }
    Ok(())
}

/// Keys under this root say what Substate itself knows: sessions, queues and
/// checks. Anyone in the repository can read and watch them. Nobody sets them.
pub const BUILT_IN: &str = "substate";
/// Who a built-in key says set it.
pub const BUILT_IN_SOURCE: &str = "substate";

/// What one built-in key should hold now.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltIn {
    pub value: Json,
    pub commit: Option<String>,
}

#[must_use]
pub fn built_in(key: &str) -> bool {
    key.split('/').next() == Some(BUILT_IN)
}

pub const MAX_RULE_INPUTS: usize = 16;
pub const MAX_RULES: usize = 64;
/// Who a derived key says set it.
pub const RULE_SOURCE: &str = "rule";

/// What a session watches: one key, or every key under a name ending in `/`.
pub fn validate_pattern(pattern: &str) -> Result<(), &'static str> {
    validate_key(pattern.strip_suffix('/').unwrap_or(pattern))
}

#[must_use]
pub fn watches(pattern: &str, key: &str) -> bool {
    pattern == key || (pattern.ends_with('/') && key.starts_with(pattern))
}

pub fn named_key(key: &str) -> Result<(), &'static str> {
    validate_key(key)?;
    if matches!(
        key.split('/').next(),
        Some("branch" | "lease" | "push" | "work")
    ) {
        return Err("expected a named status");
    }
    Ok(())
}

/// What a key holds. Crates without their own JSON dependency name it through here.
pub type Json = serde_json::Value;

pub const MAX_VALUE_BYTES: usize = 16 * 1024;
pub const MAX_VALUE_DEPTH: usize = 16;
const MAX_LABEL: usize = 64;

/// A value on one line: a string as it is, anything else as compact JSON,
/// clipped. A cleared key reads "cleared".
#[must_use]
pub fn label(value: Option<&serde_json::Value>) -> String {
    let text = match value {
        None | Some(serde_json::Value::Null) => return "cleared".into(),
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    if text.chars().count() <= MAX_LABEL {
        return text;
    }
    let mut clipped: String = text.chars().take(MAX_LABEL - 1).collect();
    clipped.push('…');
    clipped
}

fn within_depth(value: &serde_json::Value, remaining: usize) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            remaining > 0 && map.values().all(|v| within_depth(v, remaining - 1))
        }
        serde_json::Value::Array(items) => {
            remaining > 0 && items.iter().all(|v| within_depth(v, remaining - 1))
        }
        _ => true,
    }
}

pub(crate) fn validate_value(value: &serde_json::Value) -> Result<(), &'static str> {
    if !within_depth(value, MAX_VALUE_DEPTH) {
        return Err("value too deep");
    }
    if serde_json::to_vec(value)
        .map_err(|_| "invalid value")?
        .len()
        > MAX_VALUE_BYTES
    {
        return Err("value too large");
    }
    Ok(())
}

pub(crate) fn validate_detail(detail: Option<&str>) -> Result<(), &'static str> {
    if detail.is_some_and(|s| {
        s.chars().count() > 200
            || s.contains(['\u{2028}', '\u{2029}'])
            || s.contains(char::is_control)
    }) {
        return Err("invalid detail");
    }
    Ok(())
}

// Writer-supplied metadata only. Never resolve a ref or run a Git command.
fn valid_commit(id: &str) -> bool {
    (7..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Operation {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            // A key ending in / lists every key under it.
            Self::State { key: Some(key) } if key.ends_with('/') => validate_pattern(key),
            Self::State { key: Some(key) } => validate_key(key),
            Self::Set {
                key,
                value,
                commit,
                detail,
                link,
                paths,
                ..
            } => {
                validate_key(key)?;
                if matches!(
                    key.split('/').next(),
                    Some("work" | "branch" | "push" | "lease" | BUILT_IN)
                ) {
                    return Err("reserved key");
                }
                validate_value(value)?;
                if commit.as_deref().is_some_and(|id| !valid_commit(id)) {
                    return Err("invalid commit");
                }
                validate_detail(detail.as_deref())?;
                if let Some(url) = link {
                    let target = url
                        .strip_prefix("https://")
                        .or_else(|| url.strip_prefix("http://"))
                        .ok_or("invalid link")?;
                    if target.is_empty()
                        || target.starts_with('/')
                        || url.contains(char::is_whitespace)
                        || url.contains(char::is_control)
                    {
                        return Err("invalid link");
                    }
                }
                paths.iter().try_for_each(|path| crate::validate_path(path))
            }
            Self::Rule { key, all, is } => {
                named_key(key)?;
                if all.len() > MAX_RULE_INPUTS {
                    return Err("too many keys in a rule");
                }
                for pattern in all {
                    validate_pattern(pattern)?;
                    named_key(pattern.strip_suffix('/').unwrap_or(pattern))?;
                    if watches(pattern, key) {
                        return Err("a rule cannot read its own key");
                    }
                }
                if !all.is_empty() && is.is_null() {
                    return Err("a rule needs a value to compare");
                }
                validate_value(is)
            }
            Self::Subscribe { keys } => keys.iter().try_for_each(|key| validate_pattern(key)),
            Self::Renew | Self::End | Self::State { key: None } => Ok(()),
        }
    }
}

#[test]
fn rejects_builtin_writes_and_unsafe_metadata() {
    let valid = |key: &str, path: &str, detail: &str| {
        Operation::Set {
            key: key.into(),
            value: "ready".into(),
            commit: None,
            detail: Some(detail.into()),
            link: None,
            paths: vec![path.into()],
            if_version: Some(0),
        }
        .validate()
        .is_ok()
    };
    assert!(valid("deploy/web", "src/lib.rs", "ok"));
    assert!(!valid("lease/web", "a", "ok"));
    assert!(!valid("deploy//web", "a", "ok"));
    assert!(!valid("deploy/web", "../a", "ok"));
    assert!(!valid("deploy/web", "a", "a\nb"));
}

#[test]
fn status_commits_are_optional_hex_metadata() {
    let set = |commit: Option<String>| Operation::Set {
        key: "deploy/web".into(),
        value: "verified".into(),
        commit,
        detail: None,
        link: None,
        paths: Vec::new(),
        if_version: None,
    };
    assert!(set(None).validate().is_ok());
    for id in ["a".repeat(40), "B".repeat(64)] {
        assert!(set(Some(id)).validate().is_ok());
    }
    for id in [
        &"f".repeat(65)[..],
        "",
        "a1b2c3",
        "HEAD",
        "refs/heads/main",
        "abcde12\n",
        "abcdefg",
        "-abcdef0",
    ] {
        assert_eq!(set(Some(id.into())).validate(), Err("invalid commit"));
    }
}

#[test]
fn values_are_any_json_within_bounded_bytes_and_depth() {
    use serde_json::{Value, json};
    let set = |value| {
        Operation::Set {
            key: "preview/login".into(),
            value,
            commit: None,
            detail: None,
            link: None,
            paths: Vec::new(),
            if_version: Some(0),
        }
        .validate()
    };
    for value in [
        Value::Null,
        json!("ready"),
        json!(3),
        json!({"nested": [true, null, 2.5]}),
    ] {
        assert!(set(value).is_ok());
    }
    assert!(set(Value::String("x".repeat(MAX_VALUE_BYTES - 2))).is_ok());
    assert!(set(Value::String("x".repeat(MAX_VALUE_BYTES - 1))).is_err());
    let mut value = json!(false);
    for _ in 0..MAX_VALUE_DEPTH {
        value = Value::Array(vec![value]);
    }
    assert!(set(value.clone()).is_ok());
    assert!(set(json!({"deeper": value})).is_err());
}

#[test]
fn a_label_is_one_short_line() {
    use serde_json::json;
    assert_eq!(label(Some(&json!("ready"))), "ready");
    assert_eq!(label(Some(&json!({"ok": true}))), r#"{"ok":true}"#);
    assert_eq!(label(None), "cleared");
    assert_eq!(label(Some(&json!("x".repeat(80)))).chars().count(), 64);
}
