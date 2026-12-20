//! Shared state and advisory leases. Durations and server timestamps use seconds.
use crate::SessionId;
use serde::{Deserialize, Serialize};

pub const DEFAULT_TERM: u64 = 20 * 60;
pub const MAX_TERM: u64 = 2 * 60 * 60;
pub const MAX_OCCUPANCY: u64 = 30 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Get {
        key: String,
    },
    Put {
        key: String,
        value: serde_json::Value,
        if_version: Option<u64>,
    },
    Delete {
        key: String,
        if_version: Option<u64>,
    },
    State {
        key: Option<String>,
    },
    Set {
        key: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        detail: Option<String>,
        link: Option<String>,
        #[serde(default)]
        paths: Vec<String>,
        if_version: Option<u64>,
    },
    CreateResource {
        key: String,
        slots: Option<u32>,
        detail: Option<String>,
    },
    Take {
        key: String,
        wait: bool,
        term: Option<u64>,
        slots: Option<u32>,
    },
    Release {
        key: String,
    },
    Subscribe {
        keys: Vec<String>,
    },
    Renew,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// Only structured operations return JSON. A tombstone has no value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    pub key: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub detail: Option<String>,
    pub link: Option<String>,
    pub paths: Vec<String>,
    pub holders: Vec<SessionId>,
    pub queue: Vec<SessionId>,
    /// Old automatic leases never establish an explicitly created resource.
    #[serde(default)]
    pub resource_created: bool,
    pub slots: u32,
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
    Granted,
    Lost,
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

pub fn readable_key(key: &str) -> Result<(), &'static str> {
    validate_key(key)?;
    if matches!(
        key.split('/').next(),
        Some("branch" | "lease" | "push" | "work")
    ) {
        return Err("expected a named status");
    }
    Ok(())
}

pub fn named_key(key: &str) -> Result<(), &'static str> {
    readable_key(key)?;
    if key.starts_with("app/") {
        return Err("expected a named status");
    }
    Ok(())
}

pub type AppValue = serde_json::Value;

pub const MAX_APP_BYTES: usize = 16 * 1024;
pub const MAX_APP_DEPTH: usize = 16;

pub fn validate_app_key(key: &str) -> Result<(), &'static str> {
    validate_key(key)?;
    if !key.starts_with("app/") {
        return Err("expected app/ key");
    }
    Ok(())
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
    if value.is_null() {
        return Err("use delete instead of null");
    }
    if !within_depth(value, MAX_APP_DEPTH) {
        return Err("value too deep");
    }
    if serde_json::to_vec(value)
        .map_err(|_| "invalid value")?
        .len()
        > MAX_APP_BYTES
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
            Self::Get { key } | Self::Delete { key, .. } => validate_app_key(key),
            Self::Put { key, value, .. } => {
                validate_app_key(key)?;
                validate_value(value)
            }
            Self::State { key: Some(key) } => validate_key(key),
            Self::Set {
                key,
                status,
                commit,
                detail,
                link,
                paths,
                ..
            } => {
                validate_key(key)?;
                if matches!(
                    key.split('/').next(),
                    Some("work" | "branch" | "push" | "lease")
                ) {
                    return Err("reserved key");
                }
                if !word(status) || status.len() > 64 {
                    return Err("invalid status");
                }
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
            Self::CreateResource { key, slots, detail } => {
                if *slots == Some(0) || key.starts_with("lease/") {
                    return Err("invalid resource");
                }
                validate_key(&format!("lease/{key}"))?;
                validate_detail(detail.as_deref())
            }
            Self::Take { term: Some(0), .. } | Self::Take { slots: Some(0), .. } => {
                Err("invalid lease")
            }
            Self::Take { term: Some(t), .. } if *t > MAX_TERM => Err("invalid term"),
            Self::Take { key, .. } | Self::Release { key } => validate_key(&format!("lease/{key}")),
            Self::Subscribe { keys } => keys.iter().try_for_each(|key| validate_key(key)),
            Self::Renew | Self::End | Self::State { key: None } => Ok(()),
        }
    }
}

#[test]
fn rejects_builtin_writes_and_unsafe_metadata() {
    let valid = |key: &str, path: &str, detail: &str| {
        Operation::Set {
            key: key.into(),
            status: "ready".into(),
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
        status: "verified".into(),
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
fn resource_creation_requires_a_bare_name_and_optional_positive_capacity() {
    let valid = |key: &str, slots, detail: &str| {
        Operation::CreateResource {
            key: key.into(),
            slots,
            detail: Some(detail.into()),
        }
        .validate()
        .is_ok()
    };
    assert!(valid("build/mac", None, "Apple Silicon runner"));
    assert!(valid("sim", Some(2), ""));
    assert!(!valid("sim", Some(0), ""));
    assert!(!valid("lease/sim", None, ""));
    assert!(!valid("", None, ""));
    assert!(!valid("sim", None, "bad\nline"));
}

#[test]
fn application_values_bound_encoded_bytes_and_container_depth() {
    use serde_json::{Value, json};
    for key in ["app", "deploy/web", "app/", "app//x", "app/X"] {
        assert!(validate_app_key(key).is_err());
    }
    let put = |value| {
        Operation::Put {
            key: "app/preview/login".into(),
            value,
            if_version: Some(0),
        }
        .validate()
    };
    assert!(put(Value::Null).is_err());
    assert!(put(json!({"nested": [true, null, 2.5]})).is_ok());
    assert!(put(Value::String("x".repeat(MAX_APP_BYTES - 2))).is_ok());
    assert!(put(Value::String("x".repeat(MAX_APP_BYTES - 1))).is_err());
    let mut value = json!(false);
    for _ in 0..MAX_APP_DEPTH {
        value = Value::Array(vec![value]);
    }
    assert!(put(value.clone()).is_ok());
    assert!(put(json!({"deeper": value})).is_err());
}
