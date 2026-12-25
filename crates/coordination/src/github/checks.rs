//! Check timestamps order updates to one named check, never two pushes.
//! Only a verified ref transition can advance the branch head.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use substate_protocol::github::Status;
use substate_protocol::is_null_object_id;

/// How many of a branch's latest pushes are kept, and as many commits with
/// checks but no push yet.
pub const PUSHES: usize = 100;

#[derive(Default)]
pub(super) struct Branch {
    pub head: Option<String>,
    pub position: u64,
    pub pushes: BTreeMap<String, Push>,
    // Commits this branch is known to have moved past: earlier heads and
    // every push's predecessor, the latest last. A late delivery cannot bring
    // one back.
    pub superseded: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Push {
    // Checks can arrive before a push, or update its result long afterwards.
    // Older projections kept only the latest result position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_position: Option<u64>,
    // A check received first has its own result time. The later push still
    // controls when that result can be announced to sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub early_result: Option<u64>,
    pub position: Option<u64>,
    checks: BTreeMap<String, Check>,
}

#[derive(Serialize, Deserialize)]
struct Check {
    // A retry retains the old clock to reject late reports, not as evidence
    // that GitHub has started a check for this attempt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    previous: bool,
    updated_at: u64,
    status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<String>,
}

impl Branch {
    pub fn current(&self) -> Option<(&str, &Push)> {
        let head = self.head.as_deref()?;
        Some((head, self.pushes.get(head)?))
    }

    pub fn advance(&mut self, before: &str, head: &str, position: u64) -> bool {
        // A deletion still has a predecessor. Only an explicit creation can
        // follow it. The first observed push can start anywhere in history.
        let follows = match &self.head {
            Some(current) => current == before,
            None => self.position == 0 || is_null_object_id(before),
        };
        // Ingress accepts a push only while GitHub still reports its head as
        // the branch tip, so a missed or ignored delivery breaks the chain
        // without the newer push being stale. Take it unless its head is one
        // the branch already moved past, or the stored head never recovers.
        let recovers =
            self.head.as_deref() != Some(head) && !self.superseded.iter().any(|sha| sha == head);
        if !(follows || recovers) || head == before || position <= self.position {
            return false;
        }
        // Preserve the last known ref transition when advancing a legacy head.
        if let Some(previous) = self.head.take() {
            if let Some(push) = self.pushes.get_mut(&previous) {
                push.push_position.get_or_insert(self.position);
            }
            self.supersede(previous);
        }
        if !is_null_object_id(before) {
            self.supersede(before.into());
        }
        self.superseded.retain(|sha| sha != head);
        self.position = position;
        if is_null_object_id(head) {
            self.head = None;
            return true;
        }
        self.head = Some(head.into());
        let push = self.pushes.entry(head.into()).or_default();
        push.push_position = Some(position);
        if push.position.replace(position).is_some() {
            // Moving back to a previously superseded SHA starts a fresh
            // attempt. Keep the clocks to reject delayed old results.
            push.early_result = None;
            for check in push.checks.values_mut() {
                check.status = Status::Pending;
                check.previous = true;
            }
        }
        true
    }

    fn supersede(&mut self, commit: String) {
        self.superseded.retain(|sha| *sha != commit);
        self.superseded.push(commit);
    }

    /// Forget all but the latest commits. Ingress refuses a push that isn't
    /// the branch's tip, so only a recent one can still arrive late.
    pub fn trim(&mut self) {
        // One push supersedes at most the last head and its own predecessor.
        let extra = self.superseded.len().saturating_sub(2 * PUSHES);
        self.superseded.drain(..extra);
        if self.pushes.len() <= PUSHES {
            return;
        }
        for pushed in [true, false] {
            let mut oldest: Vec<_> = self
                .pushes
                .iter()
                .filter(|(_, push)| push.position.is_some() == pushed)
                .map(|(sha, push)| {
                    let current = self.head.as_ref() == Some(sha);
                    let checked = push.checks.values().map(|check| check.updated_at).max();
                    let age = (current, push.push_position, push.position, checked);
                    (age, sha.clone())
                })
                .collect();
            oldest.sort();
            oldest.truncate(oldest.len().saturating_sub(PUSHES));
            for (_, sha) in oldest {
                self.pushes.remove(&sha);
            }
        }
    }

    /// Retain the check for history or a future push, but only report a
    /// decision when the aggregate result for the current head changes.
    pub fn check(
        &mut self,
        head: &str,
        name: &str,
        (status, at): (Status, Option<&str>),
        updated_at: u64,
        position: u64,
    ) -> bool {
        let push = self.pushes.entry(head.into()).or_default();
        let before = push.status();
        let report = Check {
            updated_at,
            status,
            at: at.map(Into::into),
            previous: false,
        };
        if let Some(old) = push.checks.get_mut(name) {
            if updated_at < old.updated_at {
                return false;
            }
            if updated_at == old.updated_at {
                if old.status == status {
                    return false;
                }
                // Two conflicting results with no trustworthy order cannot
                // establish either a failure or a recovery.
                old.status = Status::Unknown;
            } else {
                *old = report;
            }
        } else {
            push.checks.insert(name.into(), report);
        }
        if before == push.status() {
            return false;
        }
        if push.position.is_none() {
            push.early_result = Some(position);
            return false;
        }
        push.early_result = None;
        push.position = Some(position);
        self.head.as_deref() == Some(head)
    }
}

impl Push {
    /// The first failed check that points somewhere, and where.
    pub fn failed_at(&self) -> Option<String> {
        self.checks
            .values()
            .filter(|check| check.status == Status::Failed && !check.previous)
            .find_map(|check| check.at.clone())
    }

    pub fn results(&self) -> impl Iterator<Item = (&str, Status, u64)> {
        self.checks
            .iter()
            .filter(|(_, check)| !check.previous)
            .map(|(name, check)| (name.as_str(), check.status, check.updated_at))
    }

    // Coordination waits for a decision even if nothing has been reported.
    // The dashboard only calls a check pending after a pending report.
    pub fn dashboard_status(&self) -> Status {
        match self.status() {
            Status::Pending
                if !self
                    .results()
                    .any(|(_, status, _)| status == Status::Pending) =>
            {
                Status::Unknown
            }
            status => status,
        }
    }

    pub fn status(&self) -> Status {
        let mut pending = self.checks.is_empty();
        for check in self.checks.values() {
            match check.status {
                Status::Failed => return Status::Failed,
                Status::Passed => (),
                _ => pending = true,
            }
        }
        if pending {
            Status::Pending
        } else {
            Status::Passed
        }
    }

    pub fn health(&self) -> Status {
        match self.status() {
            Status::Failed => Status::Red,
            Status::Passed => Status::Green,
            _ => Status::Unknown,
        }
    }
}
