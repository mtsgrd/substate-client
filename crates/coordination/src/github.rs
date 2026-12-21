//! Deterministic projection of verified GitHub facts for one authorised repository.
//! Ingress and the service own authentication, replay protection and positions.
mod checks;
mod notices;

use checks::Branch;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use substate_protocol::github::{Change, Fact, Kind, Notice, Operation, Record, Status};
use substate_protocol::{SessionId, WorkingSet, keys::BUILT_IN};

type Active = BTreeMap<SessionId, WorkingSet>;
type Deliveries = Vec<(SessionId, Notice)>;

#[derive(Default, Serialize, Deserialize)]
pub struct State {
    default_branch: String,
    branches: BTreeMap<String, Branch>,
    since_green: BTreeSet<String>,
    informed: BTreeSet<SessionId>,
    health_position: u64,
    #[serde(default)]
    health_transition: u64,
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
            Change::Renamed | Change::Revoked => return Vec::new(),
        };
        let target = notices::Target {
            slug: &fact.slug,
            branch,
            head,
            position,
            default: branch == &self.default_branch,
        };
        let previous = self.health();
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
                        self.since_green.extend(files.keys().cloned());
                        deliveries.extend(target.landed(active, before, files));
                    }
                }
            }
            Change::Check {
                name,
                status,
                updated_at,
                ..
            } => {
                if !state.check(head, name, *status, *updated_at, position) {
                    return deliveries;
                }
            }
            _ => unreachable!(),
        }

        if target.default {
            if matches!(fact.change, Change::Push { .. }) || self.health() != previous {
                self.health_transition = position;
            }
            self.health_position = position;
        }
        if let Some((_, push)) = self.branches[branch].current() {
            deliveries.extend(target.checks(
                active,
                push.status(),
                &self.since_green,
                &mut self.informed,
            ));
        }
        deliveries
    }

    fn reset_health(&mut self) {
        self.since_green.clear();
        self.informed.clear();
    }

    fn health(&self) -> Status {
        self.branches
            .get(&self.default_branch)
            .and_then(Branch::current)
            .map_or(Status::Unknown, |(_, push)| push.health())
    }

    fn health_key(&self) -> String {
        format!("{BUILT_IN}/{HEALTH}/{}", branch_words(&self.default_branch))
    }

    pub fn operate(&self, operation: Operation) -> Vec<Record> {
        let Operation::State { key } = operation;
        self.records(key.as_deref())
    }

    pub fn retire(&mut self, session: &SessionId) {
        self.informed.remove(session);
    }

    /// Taking ownership or repeating a failed check does not start a new incident.
    pub fn health_transition(&self) -> u64 {
        self.health_transition
            .max(self.default_head().map_or(0, |(b, _)| b.position))
    }

    /// Branch names, including any slashes, form one logical selector segment.
    pub fn heads(&self) -> impl Iterator<Item = (&str, &str, u64, bool)> {
        self.branches.iter().filter_map(|(name, branch)| {
            Some((
                name.as_str(),
                branch.head.as_deref()?,
                branch.position,
                name == &self.default_branch,
            ))
        })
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
    pub fn check_keys(&self) -> BTreeMap<String, substate_protocol::keys::BuiltIn> {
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
                let built_in = substate_protocol::keys::BuiltIn {
                    value: word.into(),
                    commit: Some(head.into()),
                };
                (check_word(name), built_in)
            })
            .collect()
    }

    /// Each branch's head commit, as built-in keys. A name too long for a
    /// key, or one that folds onto an earlier branch's, is left out.
    pub fn head_keys(&self) -> BTreeMap<String, substate_protocol::keys::BuiltIn> {
        let mut keys = BTreeMap::new();
        for (name, sha, ..) in self.heads() {
            let word = branch_words(name);
            if word.len() <= 160 {
                keys.entry(word)
                    .or_insert_with(|| substate_protocol::keys::BuiltIn {
                        value: sha.into(),
                        commit: Some(sha.into()),
                    });
            }
        }
        keys
    }

    /// Each branch's health, as built-in keys: red, green, pending or
    /// unknown, for its current head. Named as its head key is.
    pub fn health_keys(&self) -> BTreeMap<String, substate_protocol::keys::BuiltIn> {
        let mut keys = BTreeMap::new();
        for (name, branch) in &self.branches {
            let Some((head, push)) = branch.current() else {
                continue;
            };
            let word = branch_words(name);
            let health = match push.health() {
                Status::Red | Status::Failed => "red",
                Status::Green | Status::Passed => "green",
                Status::Pending => "pending",
                Status::Unknown => "unknown",
            };
            if word.len() <= 160 {
                keys.entry(word)
                    .or_insert_with(|| substate_protocol::keys::BuiltIn {
                        value: health.into(),
                        commit: Some(head.into()),
                    });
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
                key: format!("{BUILT_IN}/{HEADS}/{}", branch_words(&self.default_branch)),
                head: head.into(),
                status: Status::Unknown,
                position: branch.position,
            },
            Record {
                key: self.health_key(),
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

    /// Filter one recipient's pending history without consuming deferred notes.
    pub fn current(&self, mut notices: Vec<Notice>) -> Vec<Notice> {
        notices.retain(|notice| {
            let Some(branch) = self.branches.get(&notice.branch) else {
                return false;
            };
            let Some((head, push)) = branch.current() else {
                return false;
            };
            if head != notice.head {
                return false;
            }
            let default = notice.branch == self.default_branch;
            let current = push.position == Some(notice.position);
            match notice.kind {
                Kind::Landed => default && branch.position == notice.position,
                Kind::Red => current && default && push.health() == Status::Red,
                Kind::Green => current && default && push.health() == Status::Green,
                Kind::Failed => current && push.status() == Status::Failed,
                Kind::Passed => current && push.status() == Status::Passed,
            }
        });
        notices.sort_by_key(|notice| !notice.wake);
        notices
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

/// The family of built-in keys for the default branch's checks.
pub const CHECKS: &str = "checks";
/// The family of built-in keys for each branch's head commit.
pub const HEADS: &str = "heads";
/// The family of built-in keys for the default branch's health.
pub const HEALTH: &str = "health";

/// A branch name as key words: each part between slashes as a check's name
/// is made one. `Topic/Login Fix` is `topic/login-fix`.
fn branch_words(name: &str) -> String {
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
