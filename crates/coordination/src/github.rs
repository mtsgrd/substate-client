//! Deterministic projection of verified GitHub facts for one authorised repository.
//! Ingress and the service own authentication, replay protection and positions.
mod checks;
mod notices;

use checks::Branch;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use substate_protocol::github::{Change, Fact, Kind, Notice, Operation, Record, Status};
use substate_protocol::{SessionId, WorkingSet};

type Active = BTreeMap<SessionId, WorkingSet>;
type Deliveries = Vec<(SessionId, Notice)>;

#[derive(Default, Serialize, Deserialize)]
pub struct State {
    default_branch: String,
    branches: BTreeMap<String, Branch>,
    since_green: BTreeSet<String>,
    informed: BTreeSet<SessionId>,
    holder: Option<SessionId>,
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
            if target.default && push.health() == Status::Green {
                self.holder = None;
            }
        }
        deliveries
    }

    fn reset_health(&mut self) {
        self.since_green.clear();
        self.informed.clear();
        self.holder = None;
    }

    fn health(&self) -> Status {
        self.branches
            .get(&self.default_branch)
            .and_then(Branch::current)
            .map_or(Status::Unknown, |(_, push)| push.health())
    }

    fn health_key(&self) -> String {
        format!("branch/{}/health", self.default_branch)
    }

    /// Taking the fix is voluntary. Only the holder may release it, and
    /// neither action updates the result of a check or echoes to the caller.
    pub fn operate(
        &mut self,
        session: &SessionId,
        operation: Operation,
        position: u64,
    ) -> Result<Vec<Record>, &'static str> {
        let take = matches!(operation, Operation::Take { .. });
        let key = match operation {
            Operation::State { key } => return Ok(self.records(key.as_deref())),
            Operation::Take { key } | Operation::Release { key } => key,
        };
        if key != self.health_key() {
            return Err("only default branch health supports a fix owner");
        }
        if take {
            if self.health() != Status::Red {
                return Err("no failing default branch to fix");
            }
            if let Some(holder) = &self.holder {
                if holder != session {
                    return Err("fix already taken");
                }
                return Ok(self.records(Some(&key)));
            }
            self.holder = Some(session.clone());
        } else {
            if self.holder.as_ref() != Some(session) {
                return Err("only the fix owner can release it");
            }
            self.holder = None;
        }
        self.health_position = position;
        Ok(self.records(Some(&key)))
    }

    pub fn retire(&mut self, session: &SessionId) {
        self.informed.remove(session);
        if self.holder.as_ref() == Some(session) {
            self.holder = None;
        }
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

    /// The verified default branch only. A check alone never creates a head.
    pub fn default_branch_records(&self) -> Vec<Record> {
        let Some((branch, head)) = self.default_head() else {
            return Vec::new();
        };
        vec![
            Record {
                key: format!("branch/{}/head", self.default_branch),
                head: head.into(),
                status: Status::Unknown,
                holder: None,
                position: branch.position,
            },
            Record {
                key: self.health_key(),
                head: head.into(),
                status: self.health(),
                holder: self.holder.clone(),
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
        holder: None,
        position,
    }
}

#[cfg(test)]
mod tests;
