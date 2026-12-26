//! Shared wire types. Authorisation comes from the authenticated connection,
//! never from the working-set body. IDs are opaque and distinct on purpose.
pub mod analytics;
pub mod checks;
pub mod comments;
pub mod dashboard;
pub mod delivery;
pub mod diagnostics;
pub mod failures;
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
pub struct Lines {
    pub start: NonZeroU32,
    pub end: NonZeroU32,
}

impl Lines {
    /// These lines of a working set or an overlap as people read them, without
    /// the line after them that `WorkingSet::files` reports too. An overlap of
    /// one line is where two changes only touch, and stays.
    #[must_use]
    pub fn changed(self) -> Self {
        let last = NonZeroU32::new(self.end.get() - 1);
        Self {
            end: last.map_or(self.end, |last| last.max(self.start)),
            ..self
        }
    }
}

/// What a session reports of its work. A client can be newer than the server,
/// above all once a deploy is rolled back, and so can a report the server
/// saved. So a report's unknown fields are skipped, here and in what it holds,
/// and never kept. Operations refuse theirs: a condition skipped would change
/// what they do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Personal presentation only, as the title is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<Doing>,
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool: Option<Tool>,
    /// How the person opens the session in that tool. Theirs alone to see.
    #[serde(
        default,
        deserialize_with = "known",
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_session: Option<ToolSession>,
    /// Display only: pure insertions in worktree coordinates. Never use
    /// these ranges for overlap decisions; `files` counts each insertion as
    /// the base lines beside it.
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
    /// Edited paths to the same ranges on the comparison branch's newer
    /// contents, so sessions that branched off at different times compare.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rebased: BTreeMap<String, Rebased>,
    /// Where on the default branch the branch's last landed commit is, when
    /// it landed under another ID, as a rebased one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<String>,
    /// The branch is on its upstream as it stands, with no edits since, or
    /// the checkout has no remote to push to. Among sessions changing the
    /// same lines, the first pushed goes first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pushed: bool,
    /// The checked-out branch, so advice to others can name this work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The branch `base` follows, by name: the remote's default branch, onto
    /// which a landing reported to `land/BRANCH` lands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// Commits on the branch beyond `base`, newest first and at most
    /// `MAX_COMMITS`. A branch holding the commit that last changed a path
    /// on another is built on it there, so the two don't compete.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<String>,
    /// A random ID the sessions of one checkout share. Each reports all that
    /// is edited there, whoever did it, so they are never compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    pub report: ReportId,
    pub base: String,
    /// Repository-relative paths. Null means the ranges are unavailable.
    /// Each range of changed base lines also covers the line after it, and
    /// an insertion covers the base lines beside it: Git's merge conflicts
    /// on changes that touch, so touching changes share a line.
    pub files: BTreeMap<String, Option<Vec<Lines>>>,
}

/// A label only shown, or none where it names something newer than this knows.
fn known<'de, T, D>(from: D) -> Result<Option<T>, D::Error>
where
    T: serde::de::DeserializeOwned,
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(from)?;
    Ok(serde_json::from_value(value).ok())
}

/// What a session said it does next or waits for, in its own words, and when
/// it said so, in Unix seconds. It wakes no one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Doing {
    pub text: String,
    pub at: u64,
    /// It has stopped until its person answers this.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_you: bool,
    /// The session has moved on since: it was woken, or changed branch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub past: bool,
}

/// The tool a session runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    ClaudeCode,
    Codex,
}

/// A session as its tool knows it, which `id` opens only on its own computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSession {
    pub id: String,
    pub surface: Surface,
    /// Its ID on the tool's website, which opens it anywhere, phones among
    /// them: Claude Code's Remote Control gives it one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
}

/// Where a tool's session runs: its desktop app, which a link opens, or a
/// terminal, where a command does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    App,
    Terminal,
}

/// A path's ranges on newer contents: `lines[i]` is the path's `i`th range
/// there, widened over any change the branch made beside or inside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rebased {
    /// The last commit that changed the path as of the branch's head.
    pub base: String,
    pub lines: Vec<Lines>,
}

impl WorkingSet {
    /// Whether this says just what `earlier` did, but for the report's ID. A
    /// session reports again when it reconnects, in case it was ended
    /// meanwhile. Where it wasn't, that report changes nothing.
    #[must_use]
    pub fn repeats(&self, earlier: &Self) -> bool {
        *earlier
            == Self {
                report: earlier.report.clone(),
                ..self.clone()
            }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(name) = &self.repository_name {
            validate_repository_name(name)?;
        }
        if let Some(title) = &self.task_title {
            validate_task_title(title)?;
        }
        if let Some(doing) = &self.doing {
            validate_task_title(&doing.text)?;
        }
        if let Some(branch) = &self.branch {
            validate_branch(branch)?;
        }
        if let Some(name) = &self.session_name {
            validate_session_name(name)?;
        }
        if let Some(session) = &self.tool_session {
            // The dashboard shows it in a command and a link too.
            for id in [Some(&session.id), session.remote.as_ref()] {
                id.map_or(Ok(()), |id| validate_session_name(id))?;
            }
        }
        if self.report.0.trim().is_empty() || self.base.trim().is_empty() {
            return Err("missing report ID or comparison base");
        }
        if let Some(context) = &self.git {
            context.validate()?;
        }
        if self.commits.len() > MAX_COMMITS || self.commits.iter().any(|c| !is_object_id(c)) {
            return Err("invalid branch commits");
        }
        if self.landed.as_ref().is_some_and(|c| !is_object_id(c)) {
            return Err("invalid landed commit");
        }
        let id = |id: &String| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit());
        if !self.checkout.iter().all(id) {
            return Err("invalid checkout ID");
        }
        for (path, commit) in &self.origins {
            if !self.files.contains_key(path) || !is_object_id(commit) {
                return Err("invalid path origin");
            }
        }
        for (path, commit) in &self.bases {
            if !matches!(self.files.get(path), Some(Some(_))) || !is_object_id(commit) {
                return Err("invalid path base");
            }
        }
        if !self.cherry_picks.is_empty() {
            let origins: std::collections::BTreeSet<_> = self.origins.values().collect();
            for (picked, source) in &self.cherry_picks {
                // Both IDs come from one repository, so they have one length.
                if !origins.contains(picked)
                    || source.len() != picked.len()
                    || !is_object_id(source)
                    || self.cherry_picks.contains_key(source)
                {
                    return Err("invalid cherry-pick source");
                }
            }
        }
        for (path, rebased) in &self.rebased {
            if !matches!(self.files.get(path), Some(Some(lines)) if lines.len() == rebased.lines.len())
                || !is_object_id(&rebased.base)
                || rebased.lines.iter().any(|r| r.start > r.end)
            {
                return Err("invalid rebased ranges");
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
    /// the one on the other side. None when it reported no name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<String>,
    /// The other session's branch, when its checkout is on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// A yield to a session the recipient already waits for on this path:
    /// it updates the ranges without waking the recipient again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
    /// A yield to a session whose branch the recipient built on, which has
    /// changed since: the recipient should rebase onto it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rebase: bool,
    /// A yield to a session whose branch is pushed: the recipient can build
    /// on it and land right after it, instead of waiting for it to land.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pushed: bool,
    /// The recipient already waits, and this changes only whom it waits for
    /// or frees part of what it waits on: it rides along with the
    /// recipient's next wake instead of waking it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting: bool,
    /// On a yield to a pushed branch, when several pushed branches are
    /// ahead of the recipient or under its own: which one to build on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_on: Option<BuildOn>,
}

/// Which of several pushed branches a session should build on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildOn {
    /// This yield's leader, which holds the others.
    This,
    /// Another pushed branch, which holds this yield's leader.
    Other(String),
    /// None yet: no one of them holds all the others.
    Neither,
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
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    pub keys: Vec<keys::Notice>,
    pub position: u64,
    /// What became of the test failures the session asked about, each until
    /// its client says it was heard. Alone they come at the session's
    /// cursor, and older clients see nothing in them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<failures::News>,
}

impl Batch {
    /// A wake carrying what one session was told: advice in its advice key,
    /// notes in its notes key, as the service sends them.
    #[must_use]
    pub fn told(name: &str, position: u64, told: Vec<Told>) -> Self {
        let (advice, notes): (Vec<_>, Vec<_>) = told.into_iter().partition(Told::wakes);
        let keys = [
            (keys::NOTES, notes, keys::Kind::Noted),
            (keys::ADVICE, advice, keys::Kind::Changed),
        ]
        .into_iter()
        .filter(|(_, told, _)| !told.is_empty())
        .map(|(part, told, kind)| keys::Notice {
            position: told.iter().map(Told::position).max().unwrap_or(position),
            key: keys::session_key(name, part),
            status: Told::status(&told),
            kind,
            commit: None,
            told,
            messages: Vec::new(),
            deploy: None,
            standing: false,
            no_deploy: false,
            detail: None,
            link: None,
        })
        .collect();
        Self {
            keys,
            position,
            failures: vec![],
        }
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
    fn comments(
        &mut self,
        _actor: &Registration,
        _operation: comments::Operation,
    ) -> Result<Vec<comments::Comment>, &'static str> {
        Err("comments unavailable")
    }
    fn failures(
        &mut self,
        _actor: &Registration,
        _operation: failures::Operation,
    ) -> Result<failures::Answer, &'static str> {
        Err("test failures unavailable")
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

/// The longest session name, in bytes (each one ASCII character).
pub const MAX_SESSION_NAME: usize = 100;

/// Only what is safe as one shell word, since the dashboard shows it in a
/// command. Other names still work locally and are never sent.
pub fn validate_session_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty()
        || name.len() > MAX_SESSION_NAME
        || name.starts_with('-')
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        return Err("expected a session name of letters, digits, hyphens or underscores");
    }
    Ok(())
}

/// What may identify a session on the wire, where it is one path segment: at most 128
/// ASCII letters, digits, dots, underscores and hyphens, and neither `.` nor `..`. Every
/// session name is one.
pub fn validate_session_id(id: &str) -> Result<(), &'static str> {
    if matches!(id, "" | "." | "..")
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err("invalid session id");
    }
    Ok(())
}

/// How many of a branch's commits a report lists.
pub const MAX_COMMITS: usize = 128;

/// A Git branch name as advice shows it: one line, no spaces.
pub fn validate_branch(branch: &str) -> Result<(), &'static str> {
    if branch.is_empty()
        || branch.len() > 255
        || branch.contains(|c: char| c.is_control() || c.is_whitespace())
    {
        return Err("expected a branch name of up to 255 bytes without spaces");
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
fn a_session_id_is_one_path_segment() {
    for id in ["login", "auto-0f3a", "v1.2_x", "..a", &"x".repeat(128)] {
        assert!(validate_session_id(id).is_ok());
    }
    for id in ["", ".", "..", "a/b", "a b", "a%2F", "é", &"x".repeat(129)] {
        assert!(validate_session_id(id).is_err());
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

/// A full Git object ID as Git prints one: 40 (SHA-1) or 64 (SHA-256)
/// lowercase hexadecimal digits. The one test for a commit, tree or blob ID.
#[must_use]
pub fn is_object_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && is_lower_hex(id)
}

/// Git's null object ID, all zeros at either length, which names no object:
/// what a push that creates a branch starts from and one that deletes it ends at.
#[must_use]
pub fn is_null_object_id(id: &str) -> bool {
    is_object_id(id) && id.bytes().all(|b| b == b'0')
}

pub(crate) fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Now, in the seconds since the Unix epoch that a key's source and the
/// service's timestamps count. A clock set before 1970 reads 0.
#[must_use]
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Wall time read once at the start, then carried on by the monotonic clock,
/// so a process's times never step back when the system clock is set.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    started: std::time::Duration,
    start: std::time::Instant,
}

impl Clock {
    /// Start a clock at the current wall time.
    ///
    /// # Errors
    /// Returns an error if the system clock is set before 1970.
    pub fn start() -> Result<Self, std::time::SystemTimeError> {
        Ok(Self {
            started: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?,
            start: std::time::Instant::now(),
        })
    }

    /// The wall time it started at, since the Unix epoch.
    #[must_use]
    pub fn started(&self) -> std::time::Duration {
        self.started
    }

    /// The time since it started.
    #[must_use]
    pub fn elapsed(&self) -> std::time::Duration {
        self.start.elapsed()
    }

    /// Now, since the Unix epoch: the start's wall time and the time since.
    #[must_use]
    pub fn now(&self) -> std::time::Duration {
        self.started + self.elapsed()
    }
}

#[cfg(test)]
fn full_report() -> serde_json::Value {
    let commit = "a".repeat(40);
    serde_json::json!({
        "doing": {"text": "Fix the test", "at": 1, "needs_you": true},
        "tool": "codex",
        "tool_session": {"id": "one", "surface": "app", "remote": "session_1"},
        "git": {"slug": "example/api", "branch": null, "head": commit, "upstream_head": null},
        "rebased": {"a": {"base": commit, "lines": [{"start": 1, "end": 2}]}},
        "report": "r", "base": "b", "files": {"a": [{"start": 1, "end": 2}]},
    })
}

#[test]
fn a_newer_clients_report_reads_without_what_it_added() {
    let mut newer = full_report();
    for place in [
        "",
        "/doing",
        "/tool_session",
        "/git",
        "/rebased/a",
        "/rebased/a/lines/0",
        "/files/a/0",
    ] {
        newer.pointer_mut(place).unwrap()["added"] = serde_json::json!({"later": true});
    }
    let read: WorkingSet = serde_json::from_value(newer).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), full_report());
}

#[test]
fn a_tool_or_a_place_it_runs_that_came_later_is_one_not_shown() {
    let mut newer = full_report();
    newer["tool"] = "later".into();
    newer["tool_session"]["surface"] = "later".into();
    let work: WorkingSet = serde_json::from_value(newer).unwrap();
    assert_eq!((work.tool, work.tool_session), (None, None));
    assert!(work.doing.is_some());
}

/// Whether a report of one file, `a`, is valid with these fields set.
#[cfg(test)]
fn reports_with(fields: &serde_json::Value) -> bool {
    let mut report = serde_json::json!({"report": "r", "base": "b", "files": {"a": null}});
    for (field, value) in fields.as_object().unwrap() {
        report[field] = value.clone();
    }
    let work: WorkingSet = serde_json::from_value(report).unwrap();
    work.validate().is_ok()
}

#[test]
fn a_checkout_is_named_by_an_id_and_never_by_its_path() {
    let names = ["a1".repeat(16), "/home/someone/src/their-project1".into()];
    let named = names.map(|name| reports_with(&serde_json::json!({"checkout": name})));
    assert_eq!(named, [true, false]);
}

#[test]
fn an_origin_is_a_commit_behind_a_reported_path() {
    use serde_json::json;
    for (origins, valid) in [
        (json!({}), true),
        (json!({"a": "a".repeat(40)}), true),
        (json!({"a": "b".repeat(64)}), true),
        (json!({"a": "branch"}), false),
        (json!({"b": "a".repeat(40)}), false),
    ] {
        assert_eq!(
            reports_with(&json!({"origins": origins})),
            valid,
            "{origins}"
        );
    }
}

#[test]
fn a_cherry_pick_joins_two_commits_of_one_kind_and_needs_an_origin() {
    use serde_json::json;
    let (id, other) = ("b".repeat(64), "a".repeat(64));
    let origin = json!({"a": &id});
    for (source, origins, valid) in [
        (&other, &origin, true),
        (&"branch".into(), &origin, false),
        (&"a".repeat(40), &origin, false),
        (&id, &origin, false),
        (&other, &json!({}), false),
    ] {
        let work = json!({"cherry_picks": {&id: source}, "origins": origins});
        assert_eq!(reports_with(&work), valid, "{work}");
    }
}

/// A base commit names the contents that a path's ranges count from.
#[test]
fn a_paths_base_is_a_commit_and_needs_its_ranges() {
    use serde_json::json;
    let (commit, lines) = ("a".repeat(40), json!([{"start": 1, "end": 2}]));
    for (base, lines, valid) in [
        (commit.as_str(), &lines, true),
        (&commit, &json!(null), false),
        ("branch", &lines, false),
    ] {
        let work = json!({"bases": {"a": base}, "files": {"a": lines}});
        assert_eq!(reports_with(&work), valid, "{work}");
    }
}
