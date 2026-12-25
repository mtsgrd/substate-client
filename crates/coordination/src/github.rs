//! Deterministic projection of verified GitHub facts for one authorised repository.
//! Ingress and the service own authentication, replay protection and positions.
mod checks;
mod notices;
mod pulls;
pub mod rows;

use checks::Branch;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use substate_protocol::github::{Change, Fact, Notice, Operation, Record, Status};
use substate_protocol::keys::{self, About, BuiltIn, HEADS, HEALTH, built_in_key};
use substate_protocol::{SessionId, WorkingSet};

type Active = BTreeMap<SessionId, WorkingSet>;
type Deliveries = Vec<(SessionId, Notice)>;

#[derive(Default, Serialize, Deserialize)]
pub struct State {
    default_branch: String,
    branches: BTreeMap<String, Branch>,
    /// Sessions told the default branch is red, to be told when it recovers.
    informed: BTreeSet<SessionId>,
    health_position: u64,
    /// Open pull requests with a review or a place in the merge queue.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pulls: BTreeMap<u64, pulls::Pull>,
}

impl State {
    pub fn apply(&mut self, fact: &Fact, position: u64, active: &Active) -> Deliveries {
        if matches!(fact.change, Change::Revoked) {
            *self = Self::default();
            return Vec::new();
        }
        // A verified rename preserves the repository identity. If the default
        // changes, the old branch's incident cannot follow it to a new key.
        if self.default_branch != fact.default_branch {
            self.default_branch.clone_from(&fact.default_branch);
            self.reset_health();
            self.health_position = position;
        }

        let (branch, head) = match &fact.change {
            Change::Push { branch, head, .. } | Change::Check { branch, head, .. } => {
                (branch, head)
            }
            Change::Review(review) => {
                pulls::reviewed(&mut self.pulls, review);
                return Vec::new();
            }
            Change::Pull {
                number,
                branch,
                state,
                link,
            } => {
                pulls::moved(&mut self.pulls, *number, branch, state, link);
                return Vec::new();
            }
            Change::Renamed | Change::Revoked => return Vec::new(),
        };
        let target = notices::Target {
            slug: &fact.slug,
            branch,
            head,
            position,
            default: branch == &self.default_branch,
        };
        let mut deliveries = Vec::new();
        let state = self.branches.entry(branch.clone()).or_default();
        match &fact.change {
            Change::Push { before, files, .. } => {
                let was_green = state
                    .current()
                    .is_some_and(|(_, p)| p.health() == Status::Green);
                if !state.advance(before, head, position) {
                    return deliveries;
                }
                if target.default {
                    let deleted = state.head.is_none();
                    if was_green || deleted {
                        self.reset_health();
                    }
                    if !deleted {
                        deliveries.extend(target.landed(active, before, files));
                    }
                } else if self.health() == Status::Red
                    && let Some((_, head)) = self.default_head()
                {
                    let (branch, head) = (self.default_branch.clone(), head.to_owned());
                    let red = notices::Target {
                        slug: &fact.slug,
                        branch: &branch,
                        head: &head,
                        position,
                        default: true,
                    };
                    deliveries.extend(target.builds_on_red(active, &red, &mut self.informed));
                }
            }
            Change::Check {
                name,
                status,
                updated_at,
                at,
                ..
            } => {
                let result = (*status, at.as_deref());
                if !state.check(head, name, result, *updated_at, position) {
                    return deliveries;
                }
            }
            _ => unreachable!(),
        }

        if target.default {
            self.health_position = position;
        }
        if let Some((_, push)) = self.branches[branch].current() {
            deliveries.extend(target.checks(active, push.status(), &mut self.informed));
        }
        deliveries
    }

    fn reset_health(&mut self) {
        self.informed.clear();
    }

    fn health(&self) -> Status {
        self.branches
            .get(&self.default_branch)
            .and_then(Branch::current)
            .map_or(Status::Unknown, |(_, push)| push.health())
    }

    pub fn operate(&self, operation: Operation) -> Vec<Record> {
        let Operation::State { key } = operation;
        self.records(key.as_deref())
    }

    /// Whether that changed anything.
    pub fn retire(&mut self, session: &SessionId) -> bool {
        self.informed.remove(session)
    }

    fn default_head(&self) -> Option<(&Branch, &str)> {
        let branch = self.branches.get(&self.default_branch)?;
        Some((branch, branch.head.as_deref()?))
    }

    /// These sessions received a failure notice since the last recovery.
    pub fn informed_sessions(&self) -> &BTreeSet<SessionId> {
        &self.informed
    }

    /// The latest result of each check on this exact revision only.
    pub fn default_checks(&self) -> impl Iterator<Item = (&str, Status, u64)> {
        self.default_head()
            .and_then(|(branch, _)| branch.current())
            .into_iter()
            .flat_map(|(_, push)| push.results())
    }

    /// What the built-in check keys hold: each check on the default branch's
    /// head as a word, for that commit. Empty once access is revoked.
    pub fn check_keys(&self) -> BTreeMap<String, BuiltIn> {
        let Some((_, head)) = self.default_head() else {
            return BTreeMap::new();
        };
        self.default_checks()
            .map(|(name, status, _)| {
                let word = match status {
                    Status::Failed | Status::Red => "failed",
                    Status::Passed | Status::Green => "passed",
                    Status::Pending => "pending",
                    Status::Unknown => "unknown",
                };
                let built_in = BuiltIn {
                    value: word.into(),
                    commit: Some(head.into()),
                    ..BuiltIn::default()
                };
                (check_word(name), built_in)
            })
            .collect()
    }

    /// Each branch's head commit, as built-in keys.
    pub fn head_keys(&self) -> BTreeMap<String, BuiltIn> {
        self.branch_keys(|_, branch| {
            let sha = branch.head.as_deref()?;
            Some(BuiltIn {
                value: sha.into(),
                commit: Some(sha.into()),
                ..BuiltIn::default()
            })
        })
    }

    /// Each branch's health, as built-in keys: red, green or unknown, for
    /// its current head.
    pub fn health_keys(&self) -> BTreeMap<String, BuiltIn> {
        self.branch_keys(|name, branch| {
            let (head, push) = branch.current()?;
            let health = match push.health() {
                Status::Red => "red",
                Status::Green => "green",
                _ => "unknown",
            };
            // A result wakes the one session sitting on that head; a
            // push, still pending, wakes no one.
            let result = matches!(health, "red" | "green");
            Some(BuiltIn {
                value: health.into(),
                commit: Some(head.into()),
                detail: (health == "red").then(|| push.failed_at()).flatten(),
                about: result.then(|| About::Head(name.to_owned(), head.to_owned())),
                link: None,
            })
        })
    }

    /// Each reviewer's latest review of an open pull request, by its branch.
    pub fn review_keys(&self) -> BTreeMap<String, BuiltIn> {
        pulls::reviews(&self.pulls)
    }

    /// Each branch in GitHub's merge queue, or that fell out of it.
    pub fn merge_queue_keys(&self) -> BTreeMap<String, BuiltIn> {
        pulls::queue(&self.pulls)
    }

    /// A key for each branch `key` gives one, named by the branch's words. A
    /// name too long for a key, or one that folds onto an earlier branch's,
    /// is left out.
    fn branch_keys(
        &self,
        key: impl Fn(&str, &Branch) -> Option<BuiltIn>,
    ) -> BTreeMap<String, BuiltIn> {
        let mut keys = BTreeMap::new();
        for (name, branch) in &self.branches {
            let word = branch_words(name);
            if word.len() <= 160
                && !keys.contains_key(&word)
                && let Some(value) = key(name, branch)
            {
                keys.insert(word, value);
            }
        }
        keys
    }

    /// The verified default branch only. A check alone never creates a head.
    pub fn default_branch_records(&self) -> Vec<Record> {
        let Some((branch, head)) = self.default_head() else {
            return Vec::new();
        };
        vec![
            Record {
                key: head_key(&self.default_branch),
                head: head.into(),
                status: Status::Unknown,
                position: branch.position,
            },
            Record {
                key: branch_key(HEALTH, &self.default_branch),
                head: head.into(),
                status: self.health(),
                position: self.health_position,
            },
        ]
    }

    /// Latest attempt per default-branch SHA, ordered by push, not by checks.
    /// The record position identifies the latest result. Older snapshots can
    /// recover the current ref position but may lack earlier push positions.
    pub fn default_pushes(&self, limit: usize) -> Vec<(Record, Option<u64>)> {
        if limit == 0 {
            return Vec::new();
        }
        let Some((branch, current)) = self.default_head() else {
            return Vec::new();
        };
        // Keep only the requested window. Calculate check results for it once.
        let mut recent = BTreeMap::new();
        for (head, push) in &branch.pushes {
            let Some(position) = push.position else {
                continue;
            };
            let pushed = (head == current)
                .then_some(branch.position)
                .or(push.push_position);
            recent.insert((pushed, position, head), push);
            if recent.len() > limit {
                recent.pop_first();
            }
        }
        recent
            .into_iter()
            .rev()
            .map(|((pushed, position, head), push)| {
                let result = push.early_result.unwrap_or(position);
                (push_record(head, result, push.dashboard_status()), pushed)
            })
            .collect()
    }

    fn records(&self, key: Option<&str>) -> Vec<Record> {
        let mut records: BTreeMap<_, _> = self
            .default_branch_records()
            .into_iter()
            .map(|record| (record.key.clone(), record))
            .collect();
        for branch in self.branches.values() {
            for (head, push) in &branch.pushes {
                let Some(position) = push.position else {
                    continue;
                };
                let result = push_record(head, position, push.status());
                let status = result.status;
                let record = records.entry(result.key.clone()).or_insert(result);
                // A commit can appear on two branches with different checks.
                // Its unqualified key must not arbitrarily select one of them.
                if record.status != status {
                    record.status = Status::Unknown;
                }
                record.position = record.position.max(position);
            }
        }
        records
            .into_values()
            .filter(|record| key.is_none_or(|key| record.key == key))
            .collect()
    }
}

fn push_record(head: &str, position: u64, status: Status) -> Record {
    Record {
        key: format!("push/{head}"),
        head: head.into(),
        status,
        position,
    }
}

#[cfg(test)]
mod tests;

/// A landing a CI of your own reports, by a session or as a source:
/// `land/BRANCH` set to `landed` with the commit that landed. The branch
/// and that commit.
#[must_use]
pub fn reported_landing(op: &keys::Operation) -> Option<(String, String)> {
    let keys::Operation::Set {
        key,
        value,
        commit: Some(commit),
        ..
    } = op
    else {
        return None;
    };
    landing(key, value, commit)
}

/// The one landing rule, for a key, its value and its commit.
#[must_use]
pub fn landing(key: &str, value: &keys::Json, commit: &str) -> Option<(String, String)> {
    let branch = key
        .strip_prefix("land/")
        .filter(|branch| !branch.is_empty())?;
    (value.as_str() == Some("landed")).then(|| (branch.to_owned(), commit.to_owned()))
}

/// Whether a CI says it is still testing a landing or a trial of a branch. Its
/// end is what wakes, so this is only there to read.
#[must_use]
pub fn landing_under_way(key: &str, value: &keys::Json) -> bool {
    key.strip_prefix("land/").is_some_and(|b| !b.is_empty())
        && matches!(value.as_str(), Some("running" | "try-running"))
}

/// What a reported landing tells, as a push to the default branch does:
/// each session whose lines the landed branch changed hears where, and the
/// default branch's head key moves to the commit that landed. The default
/// branch is the one the landed branch's session compares against. Lines
/// compare as in advice, from the sessions' latest reports alone, so the
/// service and a local daemon need nothing else.
#[must_use]
pub fn reported(
    active: &Active,
    (branch, commit): (&str, &str),
    position: u64,
) -> (Deliveries, BTreeMap<String, BuiltIn>) {
    let on = |work: &&WorkingSet| work.branch.as_deref() == Some(branch);
    let default = active
        .values()
        .filter(on)
        .chain(active.values())
        .find_map(|work| work.default_branch.as_deref());
    let Some(default) = default else {
        return (Vec::new(), BTreeMap::new());
    };
    let mut coordinator = crate::Coordinator::default();
    for (at, (session, work)) in (1..).zip(active) {
        coordinator.apply(session, at, work.clone());
    }
    let notices = coordinator
        .landed(branch)
        .into_iter()
        .map(|(session, path, lines)| {
            let notice = Notice {
                position,
                kind: substate_protocol::github::Kind::Landed,
                head: commit.into(),
                branch: default.into(),
                path: Some(path),
                lines: Some(lines),
            };
            (session, notice)
        })
        .collect();
    let head = BuiltIn {
        value: commit.into(),
        commit: Some(commit.into()),
        ..BuiltIn::default()
    };
    (notices, BTreeMap::from([(branch_words(default), head)]))
}

/// The key of a branch's health, as GitHub reports it.
#[must_use]
pub fn health_key(branch: &str) -> String {
    branch_key(HEALTH, branch)
}

/// The built-in key holding a branch's head commit, as clients read it.
#[must_use]
pub fn head_key(branch: &str) -> String {
    branch_key(HEADS, branch)
}

/// A branch's built-in key in a family: its words under the family.
fn branch_key(family: &str, branch: &str) -> String {
    built_in_key(family, &branch_words(branch))
}

/// Whether two names are one branch, in a key's words or its own.
#[must_use]
pub fn same_branch(a: &str, b: &str) -> bool {
    branch_words(a) == branch_words(b)
}

/// A branch name as key words: each part between slashes as a check's name
/// is made one. `Topic/Login Fix` is `topic/login-fix`.
#[must_use]
pub fn branch_words(name: &str) -> String {
    name.split('/')
        .map(check_word)
        .collect::<Vec<_>>()
        .join("/")
}

/// A check's name as one key word: lower case, with a hyphen for each run
/// of anything else. `Build (linux)` is `build-linux`.
fn check_word(name: &str) -> String {
    let mut word = String::new();
    for c in name.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_' {
            word.push(c);
        } else if !word.is_empty() && !word.ends_with('-') {
            word.push('-');
        }
    }
    let word = word.trim_end_matches('-');
    if word.is_empty() {
        "check".into()
    } else {
        word.chars().take(100).collect()
    }
}

#[test]
fn a_check_name_becomes_one_key_word() {
    for (name, word) in [
        ("Build (linux)", "build-linux"),
        ("unit", "unit"),
        ("CI / e2e_tests v1.2", "ci-e2e_tests-v1.2"),
        ("--", "check"),
    ] {
        assert_eq!(check_word(name), word);
    }
}
