use crate::{Action, HELP};
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use substate_protocol::{
    SessionId, keys, keys::Operation, validate_repository_name, validate_task_title,
};

// Missing flags preserve the existing value. An explicit empty string
// suppresses a label, including an otherwise available remote name.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Labels {
    pub task_title: Option<String>,
    pub repository_name: Option<String>,
}

impl Labels {
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(title) = self.task_title.as_deref().filter(|s| !s.is_empty()) {
            validate_task_title(title)?;
        }
        if let Some(name) = self.repository_name.as_deref().filter(|s| !s.is_empty()) {
            validate_repository_name(name)?;
        }
        Ok(())
    }
}

pub(super) fn session(words: &[&str]) -> io::Result<(Action, SessionId)> {
    session_with(words, crate::identity::default_session)
}

/// Whether a command names no session and so acts as the one this checkout
/// started.
pub(super) fn own_session(words: &[&str]) -> bool {
    matches!(words, ["start" | "end" | "watch"] | ["watch", "--now"])
        || matches!(words, ["set", ..]) && !words.contains(&"--session")
}

fn session_with(
    words: &[&str],
    default: impl FnOnce() -> io::Result<SessionId>,
) -> io::Result<(Action, SessionId)> {
    if own_session(words) {
        return Ok((Action::parse(words)?, default()?));
    }
    if let ["start", options @ ..] = words {
        let mut flags = options;
        let mut name = None;
        let mut labels = Labels::default();
        while let [flag, value, rest @ ..] = flags {
            if *flag != "--session" && value.starts_with("--") {
                return Err(io::Error::other(HELP));
            }
            match *flag {
                "--session" if name.is_none() => name = Some(SessionId((*value).into())),
                "--title" if labels.task_title.is_none() => {
                    labels.task_title = Some((*value).into())
                }
                "--repository-name" if labels.repository_name.is_none() => {
                    labels.repository_name = Some((*value).into())
                }
                _ => return Err(io::Error::other(HELP)),
            }
            flags = rest;
        }
        if !flags.is_empty() {
            return Err(io::Error::other(HELP));
        }
        labels.validate().map_err(io::Error::other)?;
        let action = if labels == Labels::default() {
            Action::Start
        } else {
            Action::StartWith(labels)
        };
        return Ok((action, name.ok_or_else(|| io::Error::other(HELP))?));
    }
    let [command @ .., "--session", name] = words else {
        return Err(io::Error::other(HELP));
    };
    Ok((Action::parse(command)?, SessionId((*name).into())))
}

impl Action {
    pub fn parse(words: &[&str]) -> io::Result<Self> {
        let operation = match words {
            ["start"] => return Ok(Self::Start),
            ["watch"] => return Ok(Self::Wait),
            // For scripts and checks: print waiting wakes now, or nothing.
            ["watch", "--now"] => return Ok(Self::Read),
            // Every named watch ends with its wake. Older scripts and
            // checkouts still ask for that.
            ["watch", "--once", keys @ ..] if !keys.is_empty() => {
                return Self::parse(&[&["watch"], keys].concat());
            }
            [_, key, ..] if key.starts_with("--") => return Err(io::Error::other(HELP)),
            ["watch", keys @ ..] => Operation::Subscribe {
                keys: patterns(keys)?,
                heard: vec![],
                read: Default::default(),
                once: false,
            },
            ["unwatch", keys @ ..] => Operation::Unsubscribe {
                keys: patterns(keys)?,
            },
            ["end"] => return Ok(Self::End),
            // A listing is the keys people set; under a prefix, every key.
            ["keys"] => Operation::State { key: None },
            ["keys", pattern] if keys::is_pattern(pattern) => Operation::State {
                key: patterns(&[pattern])?.pop(),
            },
            ["keys", key] => {
                return Err(io::Error::other(format!(
                    "expected a pattern: {key}/** lists every key under {key}/"
                )));
            }
            ["read", key] if !keys::is_pattern(key) => Operation::State {
                key: Some((*key).into()),
            },
            ["set", key, status, flags @ ..] => set(key, status, flags)?,
            ["tell", to, text] => Operation::Tell {
                to: (*to).into(),
                text: (*text).into(),
            },
            ["rule", key, "--remove"] => Operation::Rule {
                key: (*key).into(),
                all: vec![],
                is: keys::Json::Null,
            },
            ["rule", key, "--all", rest @ ..] => {
                let [all @ .., "--is", is] = rest else {
                    return Err(io::Error::other(HELP));
                };
                if all.is_empty() || all.iter().any(|name| name.starts_with("--")) {
                    return Err(io::Error::other(HELP));
                }
                Operation::Rule {
                    key: (*key).into(),
                    all: patterns(all)?,
                    is: value(is)?,
                }
            }
            _ => return Err(io::Error::other(HELP)),
        };
        operation.validate().map_err(io::Error::other)?;
        Ok(Self::Keys(operation))
    }

    pub fn starts(&self) -> bool {
        matches!(self, Self::Start | Self::StartWith(_))
    }

    /// Whether a session may do this from another worktree of its repository:
    /// a listener waits for several, and a message says nothing of files.
    pub fn anywhere(&self) -> bool {
        self.waits()
            || matches!(
                self,
                Self::Keys(Operation::Tell { .. } | Operation::Unsubscribe { .. })
            )
    }

    pub fn waits(&self) -> bool {
        matches!(
            self,
            Self::Wait | Self::Codex | Self::Keys(Operation::Subscribe { .. })
        )
    }
}

/// Names in the one pattern grammar. A trailing `/`, as clients before 0.5.0
/// wrote one, is refused with what to write instead.
fn patterns(names: &[&str]) -> io::Result<Vec<String>> {
    names
        .iter()
        .map(|name| match name.strip_suffix('/') {
            Some(prefix) => Err(io::Error::other(format!(
                "{prefix}/** covers every key under {name}"
            ))),
            None => Ok((*name).into()),
        })
        .collect()
}

pub(super) fn number<T: std::str::FromStr>(value: &str) -> io::Result<T> {
    value
        .parse()
        .map_err(|_| io::Error::other("expected an unsigned integer"))
}

/// A word is a string. Anything that reads as JSON is that JSON, and `-`
/// takes one JSON value from standard input.
fn value(text: &str) -> io::Result<keys::Json> {
    if text != "-" {
        return Ok(serde_json::from_str(text).unwrap_or_else(|_| text.into()));
    }
    let mut body = Vec::new();
    io::stdin()
        .lock()
        .take(keys::MAX_VALUE_BYTES as u64 + 1)
        .read_to_end(&mut body)?;
    serde_json::from_slice(&body).map_err(|_| io::Error::other("expected one JSON value"))
}

fn set(key: &str, status: &str, mut flags: &[&str]) -> io::Result<Operation> {
    let mut commit = None;
    let (mut detail, mut link, mut if_version) = (None, None, None);
    let mut expires_in = None;
    while let [flag, value, rest @ ..] = flags {
        match *flag {
            "--commit" if commit.is_none() => commit = Some((*value).into()),
            "--if-version" if if_version.is_none() => if_version = Some(number(value)?),
            "--for" if expires_in.is_none() => expires_in = Some(seconds(value)?),
            "--detail" if detail.is_none() => detail = Some((*value).into()),
            "--link" if link.is_none() => link = Some((*value).into()),
            _ => return Err(io::Error::other(HELP)),
        }
        flags = rest;
    }
    if !flags.is_empty() {
        return Err(io::Error::other(HELP));
    }
    Ok(Operation::Set {
        key: key.into(),
        value: value(status)?,
        commit,
        detail,
        link,
        if_version,
        expires_in,
    })
}

/// How long, such as 30m, 2h or 7d, in seconds.
fn seconds(text: &str) -> io::Result<u64> {
    let units = [('s', 1), ('m', 60), ('h', 60 * 60), ('d', 24 * 60 * 60)];
    units
        .iter()
        .find_map(|(unit, each)| {
            text.strip_suffix(*unit)?
                .parse::<u64>()
                .ok()?
                .checked_mul(*each)
        })
        .ok_or_else(|| io::Error::other("--for takes a time such as 30m, 2h or 7d"))
}

/// Whether the words ask for this.
#[cfg(test)]
fn asks(words: &str, operation: Operation) -> bool {
    let words: Vec<_> = words.split(' ').collect();
    Action::parse(&words).unwrap() == Action::Keys(operation)
}

#[test]
fn a_set_accepts_its_flags_in_any_order() {
    use substate_testkit::keys::{With, set};
    let ready = set("deploy/web", "ready")
        .explained("green", "https://example.test")
        .if_version(0);
    for flags in [
        "--detail green --if-version 0 --link https://example.test",
        "--link https://example.test --detail green --if-version 0",
    ] {
        assert!(asks(
            &format!("set deploy/web ready {flags}"),
            ready.clone()
        ));
    }
}

#[test]
fn a_set_says_how_long_it_lasts() {
    use substate_testkit::keys::{With, set};
    for (words, seconds) in [("45s", 45), ("30m", 1800), ("2h", 7200), ("7d", 604_800)] {
        let lasting = set("main/frozen", true).lasting(seconds);
        assert!(asks(
            &format!("set main/frozen true --for {words}"),
            lasting
        ));
    }
}

#[test]
fn a_watch_and_an_unwatch_name_keys_and_patterns() {
    use substate_testkit::keys::{unwatch, watch};
    let both = ["deploy/web", "build/**"];
    assert!(asks("watch deploy/web build/**", watch(&both)));
    assert!(asks("unwatch deploy/web build/**", unwatch(&both)));
    // The listener says itself when its watch ends.
    assert!(asks("watch --once deploy/web", watch(&["deploy/web"])));
}

#[test]
fn a_trailing_slash_is_told_how_to_name_the_keys_under_it() {
    let refused = Action::parse(&["watch", "build/"]).err().unwrap();
    let said = refused.to_string();
    assert_eq!(said, "build/** covers every key under build/");
}

#[test]
fn malformed_and_former_commands_are_refused() {
    for words in [
        "watch --once",
        "unwatch",
        "unwatch build/",
        "take build",
        "release build",
        "create-resource build",
        "take branch/main/health",
        "set deploy ready --paths a",
        "set substate/build ok",
        "set deploy {\"a\":1} --if-version",
        "set deploy ready --detail a --detail b",
        "set deploy ok --if-version -1",
        "set deploy ok --for 2",
        "set deploy ok --for 0h",
        "set deploy ok --for 2w",
        "set deploy null --for 2h",
        "watch deploy other//path",
        "wait",
        "wait deploy/web",
    ] {
        let split: Vec<_> = words.split(' ').collect();
        assert!(Action::parse(&split).is_err(), "{words}");
    }
}

#[test]
fn a_set_value_is_a_word_or_any_json() {
    let parsed = |text| match Action::parse(&["set", "deploy/web", text]) {
        Ok(Action::Keys(Operation::Set { value, .. })) => value,
        _ => panic!("{text}"),
    };
    assert_eq!(parsed("ready"), serde_json::json!("ready"));
    assert_eq!(parsed("3"), serde_json::json!(3));
    assert_eq!(parsed("null"), serde_json::Value::Null);
    assert_eq!(parsed(r#"{"ok":[true]}"#), serde_json::json!({"ok":[true]}));
    assert_eq!(parsed("{half"), serde_json::json!("{half"));
}

#[test]
fn a_bare_checkout_command_finds_the_checkouts_session() {
    for verb in ["start", "watch", "end"] {
        let own = || Ok(SessionId("auto-example".into()));
        let (action, name) = session_with(&[verb], own).unwrap();
        assert!(action == Action::parse(&[verb]).unwrap());
        assert_eq!(name.0, "auto-example");
    }
}

#[test]
fn a_named_session_is_taken_as_it_is() {
    for verb in ["start", "watch", "end"] {
        let words = [verb, "--session", "mine"];
        let (action, name) = session_with(&words, || unreachable!()).unwrap();
        assert!(action == Action::parse(&[verb]).unwrap());
        assert_eq!(name.0, "mine");
    }
}

#[test]
fn any_other_command_needs_its_session_named() {
    for words in [
        &["read"][..],
        &["keys"],
        &["watch", "test/login"],
        &["start", "--title", "Login"],
        &["read", "--session"],
    ] {
        assert!(session_with(words, || unreachable!()).is_err());
    }
}
