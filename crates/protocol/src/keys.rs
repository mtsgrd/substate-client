//! Shared state. Durations and server timestamps use seconds.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Starts the key of the setup guide's exercise, before a random part.
pub const HELLO: &str = "onboarding/hello-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    State {
        key: Option<String>,
    },
    /// Any JSON value. Null clears the key and keeps its version.
    Set {
        key: String,
        // Older writers send a word as `status`.
        #[serde(alias = "status")]
        value: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        detail: Option<String>,
        link: Option<String>,
        if_version: Option<u64>,
        /// Clear the key by itself this many seconds from now, unless it is
        /// set again before. A set without it lasts.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_in: Option<u64>,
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
    /// Watch `keys`, each until the session is told of a change to it.
    /// `heard` are the keys it has been told of since its last watch, whose
    /// watches end unless `keys` names them again. Only the client knows
    /// what it told, and it says so here so that no change falls between.
    Subscribe {
        keys: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        heard: Vec<String>,
        /// The version the session last read of each key named here, which it
        /// need not be told again.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        read: BTreeMap<String, u64>,
        /// How older clients, which never send `heard`, end a watch: as the
        /// key changes, told or not. Goes once none is left.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        once: bool,
    },
    /// Stop watching exactly these names. The answer is a record for each
    /// one the session didn't watch.
    Unsubscribe {
        keys: Vec<String>,
    },
    /// A short line for another session, by the name in its
    /// `substate/sessions/` key. Its listener wakes once to read it.
    Tell {
        to: String,
        text: String,
    },
    End,
}

/// A line one session told another, kept in the recipient's
/// `substate/sessions/NAME/messages` key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub position: u64,
    /// The sender, by the name in its `substate/sessions/` key.
    pub from: String,
    /// The branch the sender was on, which says whose work it speaks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub text: String,
}

impl Message {
    /// What a messages key holds, oldest first.
    #[must_use]
    pub fn list(value: &Json) -> Vec<Self> {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }

    /// The value a messages key holds for this list.
    #[must_use]
    pub fn value(list: &[Self]) -> Json {
        serde_json::to_value(list).unwrap_or_default()
    }
}

/// The longest line `substate tell` sends.
pub const MAX_MESSAGE: usize = 400;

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
    /// When the key clears by itself, unless it is set again before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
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
    /// The deploy webhook, removed 23 Dec 2026, in older records.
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
    /// On a session's own messages key, the lines others told it since its
    /// cursor, oldest first. Older clients see only the key's change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<Message>,
    /// On a deploy, what this session has landed, for its client to judge
    /// in Git whether the deploy is news to it. None wakes it regardless.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy: Option<Deploy>,
    /// The key held this when the session began to watch it, which is no
    /// news of a change. Older clients call it one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub standing: bool,
    /// The session's own work landed where deploys are reported, and it
    /// watches none of them, so none will wake it. Older clients don't say.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_deploy: bool,
    /// On a key Substate sets, more of what it says: where a check failed.
    /// Older clients leave it out, as they do the link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// On a key Substate sets, where to read about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// A deploy as one session with work of its own hears it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deploy {
    /// It succeeded, so the work in its commit is live.
    pub live: bool,
    /// The commits this session's latest landings put on the default branch.
    pub landed: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A change that wakes the session.
    Changed,
    /// A change that rides along with the session's next wake.
    Noted,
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
/// The built-in family of sessions: `substate/sessions/NAME` and its parts.
pub const SESSIONS: &str = "sessions";
/// The built-in family of the roles people define: `substate/roles/NAME`.
pub const ROLES: &str = "roles";
/// The built-in family of keys for the default branch's checks.
pub const CHECKS: &str = "checks";
/// The built-in family of keys for each branch's head commit.
pub const HEADS: &str = "heads";
/// The built-in family GitHub's branch health is reflected into.
pub const HEALTH: &str = "health";
/// The built-in family of reviews: `substate/reviews/BRANCH/REVIEWER`, and
/// `.../comments` for a reviewer's comments that give no verdict.
pub const REVIEWS: &str = "reviews";
/// The built-in family of where branches are in GitHub's merge queue.
pub const MERGE_QUEUE: &str = "merge-queue";
/// Under a reviewer's key, the comments they gave without a verdict.
pub const COMMENTS: &str = "comments";
/// A session's part for what it was told that wakes it.
pub const ADVICE: &str = "advice";
/// A session's part for what it was told that doesn't wake it.
pub const NOTES: &str = "notes";
/// A session's part for the lines other sessions sent it.
pub const MESSAGES: &str = "messages";

/// The built-in key `substate/FAMILY/NAME`. With no name, the start every key
/// of the family shares.
#[must_use]
pub fn built_in_key(family: &str, name: &str) -> String {
    format!("{BUILT_IN}/{family}/{name}")
}

/// The name in a built-in key of `family`: `NAME` for `substate/FAMILY/NAME`.
#[must_use]
pub fn in_family<'a>(key: &'a str, family: &str) -> Option<&'a str> {
    key.strip_prefix(BUILT_IN)?
        .strip_prefix('/')?
        .strip_prefix(family)?
        .strip_prefix('/')
}

/// A session's key for one part: `substate/sessions/NAME/PART`.
#[must_use]
pub fn session_key(name: &str, part: &str) -> String {
    built_in_key(SESSIONS, &format!("{name}/{part}"))
}

/// The branch a built-in health key is about, in its key's words.
#[must_use]
pub fn health_branch(key: &str) -> Option<&str> {
    in_family(key, HEALTH)
}
/// The branch and reviewer a review's key is about, in its key's words.
#[must_use]
pub fn review(key: &str) -> Option<(&str, &str)> {
    let name = in_family(key, REVIEWS)?;
    let by = name
        .strip_suffix(COMMENTS)
        .and_then(|s| s.strip_suffix('/'));
    by.unwrap_or(name).rsplit_once('/')
}

/// Who a built-in key says set it.
pub const BUILT_IN_SOURCE: &str = "substate";

/// What one built-in key should hold now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BuiltIn {
    pub value: Json,
    pub commit: Option<String>,
    pub detail: Option<String>,
    /// A new link is a change too: the next review by the same person.
    pub link: Option<String>,
    pub about: Option<About>,
}

/// The one session a change of a key is for, if there is just one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum About {
    /// A result for a branch at a commit wakes the session with that HEAD.
    Head(String, String),
    /// News of a branch wakes the session on it, wherever its HEAD is by now.
    Branch(String),
    /// The same session, told with its next wake.
    Note(String),
}

#[must_use]
pub fn built_in(key: &str) -> bool {
    key.split('/').next() == Some(BUILT_IN)
}

pub const MAX_RULE_INPUTS: usize = 16;
pub const MAX_RULES: usize = 64;
/// Who a key that expired says cleared it.
pub const EXPIRY_SOURCE: &str = "expiry";
/// The longest a key can be set for, in seconds: a year.
pub const MAX_EXPIRES_IN: u64 = 366 * 24 * 60 * 60;

/// How long a value is kept. One that clears the key has nothing to keep.
pub(crate) fn validate_expiry(expires_in: Option<u64>, value: &Json) -> Result<(), &'static str> {
    match expires_in {
        Some(_) if value.is_null() => Err("a cleared key cannot expire"),
        Some(seconds) if !(1..=MAX_EXPIRES_IN).contains(&seconds) => {
            Err("a key expires in a second to a year")
        }
        _ => Ok(()),
    }
}

/// Who a derived key says set it.
pub const RULE_SOURCE: &str = "rule";

/// One grammar for what watch, rules, roles, listings and a source's scope
/// take: a key, where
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

/// Whether the name stands for more than one key.
#[must_use]
pub fn is_pattern(pattern: &str) -> bool {
    pattern.split('/').any(|part| part == "*" || part == "**")
}

/// Whether a subscription to the name covers the key. In a name, `*` stands
/// for one part and a last `**` for one part or more.
#[must_use]
pub fn watches(pattern: &str, key: &str) -> bool {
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
    let name = in_family(key, ROLES)?;
    crate::state::source_id(name).then_some(name)
}

/// The session a `substate/sessions/NAME/messages` key holds lines for.
#[must_use]
pub fn messages_of(key: &str) -> Option<&str> {
    session_of(key, MESSAGES)
}

/// The session a `substate/sessions/NAME/advice` key tells. Its changes are
/// the dashboard's advice history.
#[must_use]
pub fn advice_of(key: &str) -> Option<&str> {
    session_of(key, ADVICE)
}

/// The session NAME in its key `substate/sessions/NAME/PART`.
fn session_of<'a>(key: &'a str, part: &str) -> Option<&'a str> {
    let name = in_family(key, SESSIONS)?
        .strip_suffix(part)?
        .strip_suffix('/')?;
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

/// The status of `Unsubscribe`'s answer for a name the session didn't watch.
pub const NOT_WATCHED: &str = "not watched";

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
    if detail.is_some_and(|s| !one_line(s, 200)) {
        return Err("a detail is one line of up to 200 characters");
    }
    Ok(())
}

pub(crate) fn one_line(s: &str, max: usize) -> bool {
    s.chars().count() <= max
        && !s.contains(['\u{2028}', '\u{2029}'])
        && !s.contains(char::is_control)
}

/// A link a key's value points at: an http or https URL with a host, in
/// one word.
pub fn validate_link(url: &str) -> Result<(), &'static str> {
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
                expires_in,
                ..
            } => {
                validate_key(key)?;
                if reserved(key) {
                    return Err("reserved key");
                }
                validate_value(value)?;
                if role_definition(key).is_some() && !value.is_null() {
                    let definition: crate::roles::Selector = serde_json::from_value(value.clone())
                        .map_err(
                            |_| "a role is {\"key\":PATTERN} with an optional \"is\" and \"does\"",
                        )?;
                    definition.validate()?;
                }
                if commit.as_deref().is_some_and(|id| !valid_commit(id)) {
                    return Err("invalid commit");
                }
                validate_detail(detail.as_deref())?;
                validate_expiry(*expires_in, value)?;
                if let Some(url) = link {
                    validate_link(url)?;
                }
                Ok(())
            }
            Self::Tell { to, text } => {
                if !word(to) {
                    return Err("invalid session");
                }
                if text.trim().is_empty() || !one_line(text, MAX_MESSAGE) {
                    return Err("a message is one line of up to 400 characters");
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
            Self::Unsubscribe { keys } if keys.is_empty() => Err("name a key to stop watching"),
            Self::Subscribe {
                keys, heard, read, ..
            } => keys
                .iter()
                .chain(heard)
                .chain(read.keys())
                .try_for_each(|key| validate_pattern(key)),
            Self::Unsubscribe { keys } => keys.iter().try_for_each(|key| validate_pattern(key)),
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
            expires_in: None,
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
        expires_in: None,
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
fn a_refused_detail_says_what_one_may_be() {
    let set = |detail: String| {
        Operation::Set {
            key: "review/login".into(),
            value: "passed".into(),
            commit: None,
            detail: Some(detail),
            link: None,
            if_version: None,
            expires_in: None,
        }
        .validate()
    };
    assert!(set("é".repeat(200)).is_ok());
    for refused in ["x".repeat(201), "two\nlines".into()] {
        assert_eq!(
            set(refused),
            Err("a detail is one line of up to 200 characters")
        );
    }
}

#[cfg(test)]
fn sets(key: &str, value: serde_json::Value) -> bool {
    let set = Operation::Set {
        key: key.into(),
        value,
        commit: None,
        detail: None,
        link: None,
        if_version: Some(0),
        expires_in: None,
    };
    set.validate().is_ok()
}

#[test]
fn values_are_any_json() {
    use serde_json::json;
    for value in [
        json!(null),
        json!("ready"),
        json!(3),
        json!({"nested": [true, null, 2.5]}),
    ] {
        assert!(sets("preview/login", value.clone()), "{value}");
    }
}

#[test]
fn a_value_is_bounded_in_bytes_and_depth() {
    use serde_json::json;
    let text = |bytes: usize| json!("x".repeat(bytes - 2));
    let nested = (0..MAX_VALUE_DEPTH).fold(json!(false), |value, _| json!([value]));
    for (value, fits) in [
        (text(MAX_VALUE_BYTES), true),
        (text(MAX_VALUE_BYTES + 1), false),
        (nested.clone(), true),
        (json!({"deeper": nested}), false),
    ] {
        assert_eq!(sets("preview/login", value), fits);
    }
}

#[test]
fn a_value_expires_in_a_second_to_a_year_and_nothing_else_does() {
    for (value, seconds, fits) in [
        (Json::from("ready"), 1, true),
        ("ready".into(), MAX_EXPIRES_IN, true),
        ("ready".into(), 0, false),
        ("ready".into(), MAX_EXPIRES_IN + 1, false),
        (Json::Null, 60, false),
    ] {
        assert_eq!(validate_expiry(Some(seconds), &value).is_ok(), fits);
    }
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
    let fixer = json!({"key": "substate/health/main", "is": "red"});
    for (key, value, valid) in [
        ("substate/roles/fixer", fixer.clone(), true),
        ("substate/roles/fixer", json!(null), true),
        (
            "substate/roles/fixer",
            json!({"key": "a", "equals": "red"}),
            false,
        ),
        ("substate/roles/fixer", json!("red"), false),
        ("substate/roles/fixer/work", fixer.clone(), false),
        ("substate/heads/main", fixer, false),
    ] {
        assert_eq!(sets(key, value.clone()), valid, "{key} {value}");
    }
}

#[test]
fn a_rule_reads_built_in_keys_and_sets_none() {
    let rule = |key: &str| Operation::Rule {
        key: key.into(),
        all: vec!["substate/health/main".into()],
        is: "green".into(),
    };
    let rules = ["ship/main", "substate/ship"].map(|key| rule(key).validate());
    assert_eq!(rules, [Ok(()), Err("reserved key")]);
}
