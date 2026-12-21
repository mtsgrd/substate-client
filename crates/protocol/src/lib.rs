//! Shared wire types. Authorisation comes from the authenticated connection,
//! never from the working-set body. IDs are opaque and distinct on purpose.
pub mod analytics;
pub mod checks;
pub mod dashboard;
pub mod delivery;
pub mod diagnostics;
pub mod github;
pub mod groups;
pub mod keys;
pub mod pairing;
pub mod roles;
pub mod routing;
pub mod state;
pub mod wire;
pub mod words;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::num::NonZeroU32;

macro_rules! id {
    ($($name:ident),+) => {$(
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);
    )+};
}
id!(
    PersonId,
    OrganisationId,
    RepositoryId,
    MachineId,
    SessionId,
    ReportId
);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    Personal(PersonId),
    Organisation(OrganisationId),
    PublicUpstream,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Scope {
    pub repository: RepositoryId,
    pub audience: Audience,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    pub scope: Scope,
    pub person: PersonId,
    pub machine: MachineId,
    pub session: SessionId,
}

/// Inclusive, one-based lines in the comparison base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lines {
    pub start: NonZeroU32,
    pub end: NonZeroU32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkingSet {
    /// Personal presentation only. Never used for identity or coordination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    /// The name the session was started with on its machine, so the
    /// dashboard can write a command ready to run. Never an identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// Display only. Pure insertions in worktree coordinates have no base
    /// lines to compare. Never use these ranges for overlap decisions.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub insertions: BTreeMap<String, Vec<Lines>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<github::GitContext>,
    /// Clean paths only. A shared commit establishes common history,
    /// whereas matching bytes or matching ranges alone never do.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub origins: BTreeMap<String, String>,
    /// Clean origin commit to locally verified cherry-pick source. Never
    /// include author, subject, patch, blob ID or content fingerprint.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cherry_picks: BTreeMap<String, String>,
    /// Edited paths to the last commit that changed them as of `base`.
    /// Sessions naming the same commit hold the same base contents, so
    /// their ranges compare even when their bases differ. Never include
    /// a blob ID or content fingerprint.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bases: BTreeMap<String, String>,
    pub report: ReportId,
    pub base: String,
    /// Repository-relative paths. Null means the ranges are unavailable.
    pub files: BTreeMap<String, Option<Vec<Lines>>>,
}

impl WorkingSet {
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(name) = &self.repository_name {
            validate_repository_name(name)?;
        }
        if let Some(title) = &self.task_title {
            validate_task_title(title)?;
        }
        if let Some(name) = &self.session_name {
            validate_session_name(name)?;
        }
        if self.report.0.trim().is_empty() || self.base.trim().is_empty() {
            return Err("missing report ID or comparison base");
        }
        if let Some(context) = &self.git {
            context.validate()?;
        }
        for (path, commit) in &self.origins {
            if !self.files.contains_key(path)
                || !matches!(commit.len(), 40 | 64)
                || !is_lower_hex(commit)
            {
                return Err("invalid path origin");
            }
        }
        for (path, commit) in &self.bases {
            if !matches!(self.files.get(path), Some(Some(_)))
                || !matches!(commit.len(), 40 | 64)
                || !is_lower_hex(commit)
            {
                return Err("invalid path base");
            }
        }
        if !self.cherry_picks.is_empty() {
            let origins: std::collections::BTreeSet<_> = self.origins.values().collect();
            for (picked, source) in &self.cherry_picks {
                if !origins.contains(picked)
                    || source.len() != picked.len()
                    || !is_lower_hex(source)
                    || self.cherry_picks.contains_key(source)
                {
                    return Err("invalid cherry-pick source");
                }
            }
        }
        for path in self.insertions.keys() {
            if !self.files.contains_key(path) {
                return Err("unreported insertion path");
            }
        }
        for (path, ranges) in &self.files {
            validate_path(path)?;
            if ranges
                .iter()
                .chain(self.insertions.get(path))
                .any(|lines| lines.is_empty() || lines.iter().any(|r| r.start > r.end))
            {
                return Err("invalid line range");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Advice {
    Continue,
    Yield,
    Possible,
    Note,
    Resume,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signal {
    pub position: u64,
    pub report: ReportId,
    pub advice: Advice,
    pub path: String,
    pub lines: Option<Lines>,
    /// The other session, by the name in its `substate/sessions/` key: on
    /// yield advice the one that goes first, on a possible overlap or a note
    /// the one on the other side. None when it reported no name. Clients up
    /// to 0.5.0 read it as `leader`, on yields only.
    #[serde(default, rename = "leader", skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
}

/// One thing Substate told a session, kept in its `substate/sessions/NAME/advice`
/// or `notes` key: overlap advice, or what GitHub said about a branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Told {
    Advice(Signal),
    GitHub(github::Notice),
}

impl Told {
    #[must_use]
    pub fn position(&self) -> u64 {
        match self {
            Self::Advice(signal) => signal.position,
            Self::GitHub(notice) => notice.position,
        }
    }

    /// What an advice or notes key holds, oldest first.
    #[must_use]
    pub fn list(value: &keys::Json) -> Vec<Self> {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }

    /// The value an advice or notes key holds for this list.
    #[must_use]
    pub fn value(list: &[Self]) -> keys::Json {
        serde_json::to_value(list).unwrap_or_default()
    }

    /// An advice or notes key's status: the newest entry's word, such as
    /// `yield` or `landed`.
    #[must_use]
    pub fn status(list: &[Self]) -> String {
        let word = match list.last() {
            Some(Self::Advice(signal)) => serde_json::to_value(signal.advice),
            Some(Self::GitHub(notice)) => serde_json::to_value(notice.kind),
            None => return String::new(),
        };
        word.ok()
            .and_then(|word| word.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// A note rides along with the session's next wake; the rest wakes it.
    #[must_use]
    pub fn wakes(&self) -> bool {
        match self {
            Self::Advice(signal) => signal.advice != Advice::Note,
            Self::GitHub(notice) => notice.kind == github::Kind::Landed,
        }
    }
}

/// A wake: the keys that changed for a session since its cursor. It wakes
/// when one of them is a change; notes ride along.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub keys: Vec<keys::Notice>,
    pub position: u64,
}

impl Batch {
    /// A wake carrying what one session was told: advice in its advice key,
    /// notes in its notes key, as the service sends them.
    #[must_use]
    pub fn told(name: &str, position: u64, told: Vec<Told>) -> Self {
        let (advice, notes): (Vec<_>, Vec<_>) = told.into_iter().partition(Told::wakes);
        let keys = [
            ("notes", notes, keys::Kind::Noted),
            ("advice", advice, keys::Kind::Changed),
        ]
        .into_iter()
        .filter(|(_, told, _)| !told.is_empty())
        .map(|(family, told, kind)| keys::Notice {
            position: told.iter().map(Told::position).max().unwrap_or(position),
            key: format!("{}/sessions/{name}/{family}", keys::BUILT_IN),
            status: Told::status(&told),
            kind,
            commit: None,
            told,
        })
        .collect();
        Self { keys, position }
    }

    #[must_use]
    pub fn wakes(&self) -> bool {
        self.keys.iter().any(|key| key.kind == keys::Kind::Changed)
    }

    /// The overlap advice its session's advice and notes keys told.
    pub fn signals(&self) -> impl Iterator<Item = &Signal> {
        self.entries().filter_map(|told| match told {
            Told::Advice(signal) => Some(signal),
            Told::GitHub(_) => None,
        })
    }

    /// What GitHub told the session about branches, through the same keys.
    pub fn notices(&self) -> impl Iterator<Item = &github::Notice> {
        self.entries().filter_map(|told| match told {
            Told::GitHub(notice) => Some(notice),
            Told::Advice(_) => None,
        })
    }

    fn entries(&self) -> impl Iterator<Item = &Told> {
        self.keys.iter().flat_map(|key| &key.told)
    }
}

/// Synchronous contract for local adapters. The transport authenticates the actor.
pub trait Service {
    fn routing(
        &mut self,
        _actor: &Registration,
        _operation: routing::Operation,
    ) -> Result<routing::Preferences, &'static str> {
        Err("routing service unavailable")
    }
    fn checks(
        &mut self,
        _actor: &Registration,
        _commit: &str,
    ) -> Result<checks::Snapshot, &'static str> {
        Err("check service unavailable")
    }
    fn keys(
        &mut self,
        _actor: &Registration,
        _operation: keys::Operation,
    ) -> Result<Vec<keys::Record>, &'static str> {
        Err("key service unavailable")
    }
    fn repository(
        &mut self,
        _actor: &Registration,
        _operation: github::Operation,
    ) -> Result<Vec<github::Record>, &'static str> {
        Err("repository service unavailable")
    }
    fn report(&mut self, actor: &Registration, work: WorkingSet) -> Result<u64, &'static str>;
    /// One nonblocking read of the stream. None means keep waiting.
    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str>;
}

/// Accept a short alias or owner/repository, never a remote URL.
pub fn validate_repository_name(name: &str) -> Result<(), &'static str> {
    if name.len() > 160
        || name.matches('/').count() > 1
        || name.split('/').any(|part| {
            matches!(part, "" | "." | "..")
                || !part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
    {
        return Err("expected a repository alias or owner/repository");
    }
    Ok(())
}

/// Only what is safe as one shell word, since the dashboard shows it in a
/// command. Other names still work locally and are never sent.
pub fn validate_session_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty()
        || name.len() > 100
        || name.starts_with('-')
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        return Err("expected a session name of letters, digits, hyphens or underscores");
    }
    Ok(())
}

pub fn validate_task_title(title: &str) -> Result<(), &'static str> {
    if title.is_empty()
        || title.trim() != title
        || title.chars().count() > 120
        || title.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return Err("expected a single-line task title of up to 120 characters");
    }
    Ok(())
}

#[test]
fn a_session_name_is_one_shell_word() {
    for name in ["login", "auto-0f3a", "fix_sign-in2"] {
        assert!(validate_session_name(name).is_ok());
    }
    for name in [
        "",
        "-rf",
        "a b",
        "a;b",
        "$(x)",
        "a/b",
        "é",
        &"x".repeat(101),
    ] {
        assert!(validate_session_name(name).is_err());
    }
}

#[test]
fn personal_labels_are_bounded() {
    for name in ["repo", "owner/my_repo-1.0"] {
        assert!(validate_repository_name(name).is_ok());
    }
    for name in [
        "",
        ".",
        "../repo",
        "/repo",
        "ssh://host/a",
        "a@b/c",
        "a/b/c",
        "a/b?token",
        &"x".repeat(161),
    ] {
        assert!(validate_repository_name(name).is_err());
    }
    assert!(validate_task_title("Fix sign-in 🔑").is_ok());
    for name in ["", " ", "a\nb", "a\u{202e}b", &"x".repeat(121)] {
        assert!(validate_task_title(name).is_err());
    }
}

pub fn validate_path(path: &str) -> Result<(), &'static str> {
    if path.contains(char::is_control)
        || path.contains('\\')
        || path.split('/').any(|p| matches!(p, "" | "." | ".."))
    {
        return Err("invalid relative path");
    }
    Ok(())
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[test]
fn provenance_is_optional_and_bounded_by_reported_paths() {
    let mut work = WorkingSet {
        task_title: None,
        session_name: None,
        insertions: Default::default(),
        repository_name: None,
        git: None,
        report: ReportId("one".into()),
        base: "base".into(),
        cherry_picks: Default::default(),
        bases: BTreeMap::new(),
        origins: BTreeMap::new(),
        files: BTreeMap::from([("a".into(), None)]),
    };
    assert!(work.validate().is_ok());
    for oid in ["a".repeat(40), "b".repeat(64)] {
        work.origins.insert("a".into(), oid);
        assert!(work.validate().is_ok());
    }
    let id = "b".repeat(64);
    for source in ["branch".into(), "a".repeat(40), id.clone()] {
        work.cherry_picks.insert(id.clone(), source);
        assert!(work.validate().is_err());
    }
    work.cherry_picks.insert(id, "a".repeat(64));
    assert!(work.validate().is_ok());
    work.origins.clear();
    assert!(work.validate().is_err());
    work.cherry_picks.clear();
    work.origins.insert("a".into(), "branch".into());
    assert!(work.validate().is_err());
    work.origins.clear();
    work.origins.insert("b".into(), "a".repeat(40));
    assert!(work.validate().is_err());
    work.origins.clear();

    // A base commit names the contents that a path's ranges count from.
    work.bases.insert("a".into(), "a".repeat(40));
    assert!(work.validate().is_err());
    let range = Lines {
        start: 1.try_into().unwrap(),
        end: 2.try_into().unwrap(),
    };
    work.files.insert("a".into(), Some(vec![range]));
    assert!(work.validate().is_ok());
    work.bases.insert("a".into(), "branch".into());
    assert!(work.validate().is_err());
}
