//! Shared state. Durations and server timestamps use seconds.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    State {
        key: Option<String>,
    },
    /// Any JSON value. Null clears the key and keeps its version.
    Set {
        key: String,
        // A webhook's delivery sends a word as `status`.
        #[serde(alias = "status")]
        value: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        detail: Option<String>,
        link: Option<String>,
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
    /// An integration source, writing the keys its grant names.
    Source,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub position: u64,
    pub key: String,
    pub status: String,
    pub kind: Kind,
    /// The commit the value is about, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// On a session's own advice or notes key, what it was told since its
    /// cursor, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub told: Vec<crate::Told>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A change that wakes the session.
    Changed,
    /// A change that rides along with the session's next wake.
    Noted,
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
/// The built-in family GitHub's branch health is reflected into.
pub const HEALTH: &str = "health";

/// The branch a built-in health key is about, in its key's words.
#[must_use]
pub fn health_branch(key: &str) -> Option<&str> {
    key.strip_prefix(BUILT_IN)?
        .strip_prefix('/')?
        .strip_prefix(HEALTH)?
        .strip_prefix('/')
}
/// Who a built-in key says set it.
pub const BUILT_IN_SOURCE: &str = "substate";

/// What one built-in key should hold now.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltIn {
    pub value: Json,
    pub commit: Option<String>,
    /// The branch and commit a change of this key is a result about: the
    /// one session there is woken, as by a key about its HEAD.
    pub about: Option<(String, String)>,
}

#[must_use]
pub fn built_in(key: &str) -> bool {
    key.split('/').next() == Some(BUILT_IN)
}

pub const MAX_RULE_INPUTS: usize = 16;
pub const MAX_RULES: usize = 64;
/// Who a derived key says set it.
pub const RULE_SOURCE: &str = "rule";

/// One grammar for what watch, rules, roles and listings take: a key, where
/// `*` stands for one part and a last `**` for one part or more, so `**`
/// alone is every key.
pub fn validate_pattern(pattern: &str) -> Result<(), &'static str> {
    if pattern.len() > 200 {
        return Err("invalid pattern");
    }
    let mut parts = pattern.split('/').peekable();
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        if part != "*" && !(part == "**" && last) && !word(part) {
            return Err("invalid pattern");
        }
    }
    Ok(())
}

/// Whether the name stands for more than one key. A stored name ending in
/// `/`, as clients before 0.5.0 wrote one, stands for every key under it:
/// a new one is refused, and one already saved keeps working.
#[must_use]
pub fn is_pattern(pattern: &str) -> bool {
    pattern.ends_with('/') || pattern.split('/').any(|part| part == "*" || part == "**")
}

/// The dashboard's `watches` in substate/web/app.js says the same for the
/// subscriptions it shows; keep the two alike.
#[must_use]
pub fn watches(pattern: &str, key: &str) -> bool {
    if let Some(legacy) = pattern.strip_suffix('/') {
        return key.len() > legacy.len() && key.starts_with(pattern);
    }
    let mut parts = key.split('/');
    for want in pattern.split('/') {
        let Some(part) = parts.next() else {
            return false;
        };
        match want {
            "**" => return true,
            "*" => (),
            _ if want != part => return false,
            _ => (),
        }
    }
    parts.next().is_none()
}

/// The role a key defines: `substate/roles/NAME`, the one built-in key
/// people set. Substate writes `substate/roles/NAME/work` beside it.
#[must_use]
pub fn role_definition(key: &str) -> Option<&str> {
    let name = key.strip_prefix("substate/roles/")?;
    crate::state::source_id(name).then_some(name)
}

/// The session a `substate/sessions/NAME/advice` key tells. Its changes are
/// the dashboard's advice history.
#[must_use]
pub fn advice_of(key: &str) -> Option<&str> {
    let name = key
        .strip_prefix("substate/sessions/")?
        .strip_suffix("/advice")?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

/// Substate's own root, which nobody sets but a role's definition.
fn reserved(key: &str) -> bool {
    built_in(key) && role_definition(key).is_none()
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
            // A pattern lists every key it covers.
            Self::State { key: Some(key) } if is_pattern(key) => validate_pattern(key),
            Self::State { key: Some(key) } => validate_key(key),
            Self::Set {
                key,
                value,
                commit,
                detail,
                link,
                ..
            } => {
                validate_key(key)?;
                if reserved(key) {
                    return Err("reserved key");
                }
                validate_value(value)?;
                if role_definition(key).is_some() && !value.is_null() {
                    let definition: crate::roles::Selector = serde_json::from_value(value.clone())
                        .map_err(|_| "a role is {\"key\":PATTERN} with an optional \"is\"")?;
                    definition.validate()?;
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
                Ok(())
            }
            Self::Rule { key, all, is } => {
                validate_key(key)?;
                if reserved(key) || built_in(key) {
                    return Err("reserved key");
                }
                if all.len() > MAX_RULE_INPUTS {
                    return Err("too many keys in a rule");
                }
                for pattern in all {
                    // Any key can be an input, built-in ones included.
                    validate_pattern(pattern)?;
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
            Self::End | Self::State { key: None } => Ok(()),
        }
    }
}

#[test]
fn rejects_builtin_writes_and_unsafe_metadata() {
    let valid = |key: &str, detail: &str| {
        Operation::Set {
            key: key.into(),
            value: "ready".into(),
            commit: None,
            detail: Some(detail.into()),
            link: None,
            if_version: Some(0),
        }
        .validate()
        .is_ok()
    };
    assert!(valid("deploy/web", "ok"));
    assert!(!valid("substate/sessions/a", "ok"));
    assert!(!valid("deploy//web", "ok"));
    assert!(!valid("deploy/web", "a\nb"));
}

#[test]
fn status_commits_are_optional_hex_metadata() {
    let set = |commit: Option<String>| Operation::Set {
        key: "deploy/web".into(),
        value: "verified".into(),
        commit,
        detail: None,
        link: None,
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

#[test]
fn one_pattern_grammar() {
    for (pattern, key, hit) in [
        ("deploy/web", "deploy/web", true),
        ("deploy/*", "deploy/web", true),
        ("deploy/*", "deploy/web/eu", false),
        ("deploy/**", "deploy/web/eu", true),
        ("deploy/**", "deploy", false),
        ("*/web", "deploy/web", true),
        ("alert/*/19/**", "alert/sentry/19/a/b", true),
        ("**", "deploy/web/eu", true),
        ("**", "substate/sessions/a/advice", true),
        ("*", "deploy", true),
        ("*", "deploy/web", false),
        ("*/**", "deploy/web", true),
        ("*/**", "deploy", false),
    ] {
        assert_eq!(watches(pattern, key), hit, "{pattern} {key}");
        assert!(validate_pattern(pattern).is_ok(), "{pattern}");
    }
    // A pattern saved by a client before 0.5.0 still matches; a new one is
    // refused.
    assert!(watches("deploy/", "deploy/web/eu") && !watches("deploy/", "deploy"));
    assert!(is_pattern("deploy/"));
    for bad in [
        "**/web",
        "deploy/**/web",
        "deploy/*x",
        "Deploy/*",
        "",
        "deploy/",
    ] {
        assert!(validate_pattern(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_role_is_the_one_built_in_key_people_set() {
    use serde_json::json;
    let set = |key: &str, value| {
        Operation::Set {
            key: key.into(),
            value,
            commit: None,
            detail: None,
            link: None,
            if_version: None,
        }
        .validate()
    };
    let fixer = json!({"key": "substate/health/main", "is": "red"});
    assert!(set("substate/roles/fixer", fixer.clone()).is_ok());
    assert!(set("substate/roles/fixer", serde_json::Value::Null).is_ok());
    assert!(set("substate/roles/fixer", json!({"key": "a", "equals": "red"})).is_err());
    assert!(set("substate/roles/fixer", json!("red")).is_err());
    assert!(set("substate/roles/fixer/work", fixer.clone()).is_err());
    assert!(set("substate/heads/main", fixer).is_err());
    let rule = |key: &str| Operation::Rule {
        key: key.into(),
        all: vec!["substate/health/main".into()],
        is: json!("green"),
    };
    assert!(rule("ship/main").validate().is_ok());
    assert_eq!(rule("substate/ship").validate(), Err("reserved key"));
}
