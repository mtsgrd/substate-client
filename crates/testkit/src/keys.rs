//! What sessions ask of a store.
use std::collections::BTreeMap;
use substate_protocol::keys::Operation;

/// Any JSON value. `Null` clears the key.
pub fn set(key: &str, value: impl Into<serde_json::Value>) -> Operation {
    Operation::Set {
        key: key.into(),
        value: value.into(),
        commit: None,
        detail: None,
        link: None,
        if_version: None,
        expires_in: None,
    }
}

/// CI's word that the branch landed as this commit.
#[must_use]
pub fn landed(branch: &str, digit: char) -> Operation {
    set(&format!("land/{branch}"), "landed").at(digit)
}

/// True while each of `all` has passed for one commit. None of them removes it.
#[must_use]
pub fn rule(key: &str, all: &[&str]) -> Operation {
    Operation::Rule {
        key: key.into(),
        all: owned(all),
        is: "passed".into(),
    }
}

#[must_use]
pub fn state(key: &str) -> Operation {
    Operation::State {
        key: Some(key.into()),
    }
}

#[must_use]
pub fn watch(keys: &[&str]) -> Operation {
    rewatch(keys, &[])
}

/// What a client's next watch sends once the session was told of `heard`.
#[must_use]
pub fn rewatch(keys: &[&str], heard: &[&str]) -> Operation {
    Operation::Subscribe {
        keys: owned(keys),
        heard: owned(heard),
        read: BTreeMap::new(),
        once: false,
    }
}

#[must_use]
pub fn unwatch(keys: &[&str]) -> Operation {
    Operation::Unsubscribe { keys: owned(keys) }
}

#[must_use]
pub fn tell(to: &str, text: &str) -> Operation {
    Operation::Tell {
        to: to.into(),
        text: text.into(),
    }
}

/// What an operation says beyond its defaults. Each panics on an operation
/// that has no such field.
#[must_use]
pub trait With {
    /// A `set`'s value is about this commit.
    fn at(self, digit: char) -> Self;
    /// A `set` applies only to this version.
    fn if_version(self, version: u64) -> Self;
    /// A `set` says more of its value, and where to read about it.
    fn explained(self, detail: &str, link: &str) -> Self;
    /// A `set` lasts this many seconds.
    fn lasting(self, seconds: u64) -> Self;
    /// A watch ends as the key changes.
    fn once(self) -> Self;
    /// A watch by a session that has read the key at this version.
    fn having_read(self, key: &str, version: u64) -> Self;
}

impl With for Operation {
    fn at(mut self, digit: char) -> Self {
        let Self::Set { commit, .. } = &mut self else {
            panic!("only a set has a commit")
        };
        *commit = Some(crate::sha(digit));
        self
    }

    fn if_version(mut self, version: u64) -> Self {
        let Self::Set { if_version, .. } = &mut self else {
            panic!("only a set has a version")
        };
        *if_version = Some(version);
        self
    }

    fn explained(mut self, more: &str, url: &str) -> Self {
        let Self::Set { detail, link, .. } = &mut self else {
            panic!("only a set is explained")
        };
        (*detail, *link) = (Some(more.into()), Some(url.into()));
        self
    }

    fn lasting(mut self, seconds: u64) -> Self {
        let Self::Set { expires_in, .. } = &mut self else {
            panic!("only a set expires")
        };
        *expires_in = Some(seconds);
        self
    }

    fn once(mut self) -> Self {
        let Self::Subscribe { once, .. } = &mut self else {
            panic!("only a watch ends")
        };
        *once = true;
        self
    }

    fn having_read(mut self, key: &str, version: u64) -> Self {
        let Self::Subscribe { read, .. } = &mut self else {
            panic!("only a watch follows a read")
        };
        read.insert(key.into(), version);
        self
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}
