use crate::{Action, HELP};
use serde::{Deserialize, Serialize};
use std::io;
use substate_protocol::{
    SessionId, github, keys::Operation, validate_repository_name, validate_task_title,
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

fn session_with(
    words: &[&str],
    default: impl FnOnce() -> io::Result<SessionId>,
) -> io::Result<(Action, SessionId)> {
    if matches!(words, ["start" | "read" | "end" | "watch"])
        || matches!(words, ["set", ..]) && !words.contains(&"--session")
    {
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
            [_, key, ..] if key.starts_with("--") => return Err(io::Error::other(HELP)),
            ["watch", keys @ ..] => Operation::Subscribe {
                keys: keys.iter().map(|s| (*s).into()).collect(),
            },
            ["read"] => return Ok(Self::Read),
            ["peek"] => return Ok(Self::Peek),
            ["end"] => return Ok(Self::End),
            ["state"] => Operation::State { key: None },
            [verb, key, flags @ ..] if key.starts_with("branch/") || key.starts_with("push/") => {
                if !flags.is_empty() || key.contains(char::is_control) {
                    return Err(io::Error::other("invalid repository key"));
                }
                let key = (*key).into();
                return Ok(Self::Repository(match *verb {
                    "state" => github::Operation::State { key: Some(key) },
                    "take" => github::Operation::Take { key },
                    "release" => github::Operation::Release { key },
                    _ => return Err(io::Error::other(HELP)),
                }));
            }
            ["state", key] => Operation::State {
                key: Some((*key).into()),
            },
            ["create-resource" | "take" | "release", key, ..] if key.starts_with("lease/") => {
                return Err(io::Error::other("use a bare resource name without lease/"));
            }
            ["release", key] => Operation::Release { key: (*key).into() },
            ["set", key, status, flags @ ..] => set(key, status, flags)?,
            ["create-resource", key, flags @ ..] => create_resource(key, flags)?,
            ["take", key, flags @ ..] => take(key, flags)?,
            _ => return Err(io::Error::other(HELP)),
        };
        operation.validate().map_err(io::Error::other)?;
        Ok(Self::Keys(operation))
    }

    pub fn starts(&self) -> bool {
        matches!(self, Self::Start | Self::StartWith(_))
    }

    pub fn waits(&self) -> bool {
        matches!(
            self,
            Self::Wait | Self::Peek | Self::Codex | Self::Keys(Operation::Subscribe { .. })
        )
    }

    pub fn blocks(&self) -> bool {
        self.waits() || matches!(self, Self::Keys(Operation::Take { wait: true, .. }))
    }
}

pub(super) fn number<T: std::str::FromStr>(value: &str) -> io::Result<T> {
    value
        .parse()
        .map_err(|_| io::Error::other("expected an unsigned integer"))
}

fn set(key: &str, status: &str, mut flags: &[&str]) -> io::Result<Operation> {
    let mut commit = None;
    let (mut detail, mut link, mut paths, mut if_version) = (None, None, vec![], None);
    while let [flag, value, rest @ ..] = flags {
        match *flag {
            "--commit" if commit.is_none() => commit = Some((*value).into()),
            "--if-version" if if_version.is_none() => if_version = Some(number(value)?),
            "--detail" if detail.is_none() => detail = Some((*value).into()),
            "--link" if link.is_none() => link = Some((*value).into()),
            "--paths" => paths.extend(value.split(',').map(String::from)),
            _ => return Err(io::Error::other(HELP)),
        }
        flags = rest;
    }
    if !flags.is_empty() {
        return Err(io::Error::other(HELP));
    }
    Ok(Operation::Set {
        key: key.into(),
        status: status.into(),
        commit,
        detail,
        link,
        paths,
        if_version,
    })
}

fn create_resource(key: &str, mut flags: &[&str]) -> io::Result<Operation> {
    let (mut slots, mut detail) = (None, None);
    while let [flag, value, rest @ ..] = flags {
        match *flag {
            "--slots" if slots.is_none() => slots = Some(number(value)?),
            "--detail" if detail.is_none() && !value.starts_with("--") => {
                detail = Some((*value).into())
            }
            _ => return Err(io::Error::other(HELP)),
        }
        flags = rest;
    }
    if !flags.is_empty() {
        return Err(io::Error::other(HELP));
    }
    Ok(Operation::CreateResource {
        key: key.into(),
        slots,
        detail,
    })
}

fn take(key: &str, mut flags: &[&str]) -> io::Result<Operation> {
    let (mut wait, mut term) = (false, None);
    while !flags.is_empty() {
        flags = match flags {
            ["--wait", rest @ ..] if !wait => {
                wait = true;
                rest
            }
            ["--term", value, rest @ ..] if term.is_none() => {
                term = Some(number(value)?);
                rest
            }
            ["--slots", ..] => {
                return Err(io::Error::other(
                    "set capacity with substate create-resource NAME --slots N --session NAME",
                ));
            }
            _ => return Err(io::Error::other(HELP)),
        };
    }
    Ok(Operation::Take {
        key: key.into(),
        wait,
        term,
        slots: None,
    })
}

#[test]
fn only_creation_accepts_capacity_and_purpose() {
    use Operation::CreateResource;
    assert!(matches!(
        Action::parse(&["create-resource", "build"]),
        Ok(Action::Keys(CreateResource { key, slots: None, detail: None })) if key == "build"
    ));
    for flags in [
        ["--slots", "2", "--detail", "Mac builders"],
        ["--detail", "Mac builders", "--slots", "2"],
    ] {
        let args = [&["create-resource", "build/mac"][..], &flags].concat();
        assert!(matches!(
            Action::parse(&args),
            Ok(Action::Keys(CreateResource { key, slots: Some(2), detail: Some(text) }))
                if key == "build/mac" && text == "Mac builders"
        ));
    }
    for args in [
        &["lease/sim"][..],
        &["branch/main/health"],
        &["sim", "--wait"],
        &["sim", "--slots"],
        &["sim", "--slots", "0"],
        &["sim", "--slots", "-1"],
        &["sim", "--slots", "1", "--slots", "2"],
        &["sim", "--detail", "a", "--detail", "b"],
        &["sim", "--detail", "a\nb"],
    ] {
        assert!(
            Action::parse(&[&["create-resource"][..], args].concat()).is_err(),
            "{args:?}"
        );
    }
}

#[test]
fn commands_reuse_protocol_validation_and_accept_flags_in_any_order() {
    let update = Action::parse(&[
        "set",
        "deploy/web",
        "ready",
        "--paths",
        "a,b",
        "--detail",
        "green build",
        "--if-version",
        "0",
        "--link",
        "https://example.test",
        "--paths",
        "c",
    ])
    .unwrap();
    assert!(matches!(
        update,
        Action::Keys(Operation::Set {
            key, status, commit: None, detail: Some(d), link: Some(l), paths, if_version: Some(0),
        }) if key == "deploy/web" && status == "ready" && d == "green build"
            && l == "https://example.test" && paths == ["a", "b", "c"]
    ));
    assert!(
        matches!(Action::parse(&["take","build","--term","42","--wait"]),
        Ok(Action::Keys(Operation::Take{key,wait:true,term:Some(42),slots:None})) if key=="build")
    );
    assert!(
        matches!(Action::parse(&["watch","deploy/web","lease/build"]),
        Ok(Action::Keys(Operation::Subscribe{keys})) if keys==["deploy/web","lease/build"])
    );
    for args in [
        &["take", "--wait"][..],
        &["take", "lease/build"],
        &["take", "build", "--slots", "2"],
        &["take", "build", "--term", "0"],
        &["take", "build", "--wait", "--wait"],
        &["take", "branch/main/health", "--wait"],
        &["take", "build", "--term"],
        &["set", "deploy", "ready", "--paths", "a,../b"],
        &["set", "lease/build", "ok"],
        &["set", "deploy", "ready", "--detail", "a", "--detail", "b"],
        &["set", "deploy", "ok", "--if-version", "-1"],
        &["watch", "deploy", "other//path"],
        &["wait"],
        &["wait", "deploy/web"],
    ] {
        assert!(Action::parse(args).is_err(), "{args:?}");
    }
}

#[test]
fn only_bare_checkout_commands_resolve_a_default_session() {
    for verb in ["start", "read", "watch", "end"] {
        let expected = Action::parse(&[verb]).unwrap();
        let (action, name) =
            session_with(&[verb], || Ok(SessionId("auto-example".into()))).unwrap();
        assert!(action == expected);
        assert_eq!(name.0, "auto-example");
        let (explicit, name) =
            session_with(&[verb, "--session", "mine"], || unreachable!()).unwrap();
        assert!(explicit == expected);
        assert_eq!(name.0, "mine");
    }
    for args in [
        &["peek"][..],
        &["state"],
        &["watch", "test/login"],
        &["start", "--title", "Login"],
        &["read", "--session"],
    ] {
        assert!(session_with(args, || unreachable!()).is_err());
    }
}
