//! FIFO admission for the queues of one store. Unlike an advisory lease,
//! a job can outlive its connection. Its place has no expiry.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use substate_protocol::{
    MachineId, SessionId,
    groups::{Group, Job, Request, State},
    keys::BuiltIn,
};

pub const DENIED: &str = "access denied";
pub const UNKNOWN_GROUP: &str = "unknown queue";
pub const UNKNOWN_JOB: &str = "unknown job";

// Bound both the durable snapshot and each queue's key.
const MAX_GROUPS: usize = 128;
const MAX_JOBS: usize = 1024;

#[derive(Default, Serialize, Deserialize)]
pub struct Workspace {
    groups: BTreeMap<String, Queue>,
}

#[derive(Serialize, Deserialize)]
struct Queue {
    limit: u32,
    // Running and uncertain jobs occupy the prefix. Waiters follow in order.
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
pub struct Entry {
    pub job: Job,
    pub machine: MachineId,
    /// The session it runs for, where its runner knew of one.
    #[serde(default)]
    pub session: Option<SessionId>,
    /// When it started waiting or running. One that lost contact keeps when
    /// it started, as nothing says when it stopped.
    #[serde(default)]
    pub since: Option<i64>,
}

#[derive(Clone, Copy)]
pub enum Delivery {
    Unsent,
    Possible,
}

impl Workspace {
    pub fn list(&self) -> Vec<Group> {
        self.groups
            .iter()
            .map(|(name, queue)| Group {
                name: name.clone(),
                limit: queue.limit,
                jobs: queue.entries.iter().map(|e| e.job.clone()).collect(),
            })
            .collect()
    }

    /// A queue's jobs with who runs them, for the people they are shown to.
    pub fn entries(&self, name: &str) -> &[Entry] {
        self.groups.get(name).map_or(&[], |queue| &queue.entries)
    }

    /// Date every job whose state changed since the last call.
    pub fn stamp(&mut self, now: i64) {
        for queue in self.groups.values_mut() {
            for entry in &mut queue.entries {
                entry.since.get_or_insert(now);
            }
        }
    }

    /// Each queue's built-in key, by name. A queue with no jobs is gone.
    pub fn keys(&self) -> BTreeMap<String, BuiltIn> {
        self.list()
            .into_iter()
            .map(|group| {
                let value = group.key();
                (
                    group.name,
                    BuiltIn {
                        value,
                        commit: None,
                        about: None,
                    },
                )
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Who ran a job, so the caller can decide who may clear it.
    pub fn runner(&self, name: &str, job: &str) -> Option<&MachineId> {
        let queue = self.groups.get(name)?;
        Some(&queue.entries[queue.index(job)?].machine)
    }

    fn queue(&mut self, name: &str) -> Result<&mut Queue, &'static str> {
        self.groups.get_mut(name).ok_or(UNKNOWN_GROUP)
    }

    pub fn apply(&mut self, machine: &MachineId, request: &Request) -> Result<(), &'static str> {
        request.validate()?;
        match request {
            Request::Run {
                name,
                limit,
                job,
                session,
            } => {
                let mut count = 0;
                for queue in self.groups.values() {
                    if queue.entries.iter().any(|e| e.job.id == *job) {
                        return Err("duplicate job");
                    }
                    count += queue.entries.len();
                }
                if count >= MAX_JOBS {
                    return Err("queue full");
                }
                if !self.groups.contains_key(name) && self.groups.len() >= MAX_GROUPS {
                    return Err("too many queues");
                }
                let queue = self.groups.entry(name.clone()).or_insert(Queue {
                    limit: *limit,
                    entries: Vec::new(),
                });
                queue.limit = *limit;
                queue.entries.push(Entry {
                    job: Job {
                        id: job.clone(),
                        state: State::Waiting,
                    },
                    machine: machine.clone(),
                    session: session.clone(),
                    since: None,
                });
                queue.promote();
            }
            Request::Finish { name, job } | Request::Clear { name, job } => {
                let queue = self.queue(name)?;
                let index = queue.index(job).ok_or(UNKNOWN_JOB)?;
                let entry = &queue.entries[index];
                if matches!(request, Request::Finish { .. }) {
                    if entry.machine != *machine {
                        return Err(DENIED);
                    }
                    if entry.job.state == State::Waiting {
                        return Err("job not running");
                    }
                } else if entry.job.state != State::Uncertain {
                    return Err("job not uncertain");
                }
                queue.leave(index);
            }
        }
        self.forget_empty();
        Ok(())
    }

    /// The transport can certify a grant was never sent even if promotion
    /// raced with cancellation. A late close after Finish is a no-op.
    pub fn disconnect(
        &mut self,
        machine: &MachineId,
        name: &str,
        job: &str,
        delivery: Delivery,
    ) -> Result<bool, &'static str> {
        let Some(queue) = self.groups.get_mut(name) else {
            return Ok(false);
        };
        let Some(index) = queue.index(job) else {
            return Ok(false);
        };
        let entry = &mut queue.entries[index];
        if entry.machine != *machine {
            return Err(DENIED);
        }
        match (&entry.job.state, delivery) {
            (State::Uncertain, _) => return Ok(false),
            (State::Running, Delivery::Possible) => entry.job.state = State::Uncertain,
            _ => queue.leave(index),
        }
        self.forget_empty();
        Ok(true)
    }

    pub fn needs_recovery(&self) -> bool {
        self.groups
            .values()
            .flat_map(|queue| &queue.entries)
            .any(|entry| entry.job.state != State::Uncertain)
    }

    /// No pre-restart waiter still has a stream to grant. Any process that
    /// might already be running must continue counting against the limit.
    pub fn recover(&mut self) {
        self.disconnect_where(|_| true);
    }

    /// Revoke a batch without accidentally promoting a departing waiter.
    pub fn disconnect_where(&mut self, lost: impl Fn(&MachineId) -> bool) {
        for queue in self.groups.values_mut() {
            queue.entries.retain_mut(|entry| {
                if !lost(&entry.machine) {
                    return true;
                }
                if entry.job.state == State::Waiting {
                    return false;
                }
                entry.job.state = State::Uncertain;
                true
            });
        }
        self.forget_empty();
    }

    // A queue lasts while it has jobs. The next run creates it again.
    fn forget_empty(&mut self) {
        self.groups.retain(|_, queue| !queue.entries.is_empty());
    }
}

impl Queue {
    fn index(&self, job: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.job.id == job)
    }

    /// A job gives up its place, and waiters start in any slot it frees.
    fn leave(&mut self, index: usize) {
        self.entries.remove(index);
        self.promote();
    }

    // Start waiters in order while slots are free. A lowered limit lets
    // jobs already running finish, and starts no one until they do.
    fn promote(&mut self) {
        let mut occupied = self
            .entries
            .iter()
            .filter(|e| e.job.state != State::Waiting)
            .count();
        for entry in &mut self.entries {
            if occupied >= self.limit as usize {
                break;
            }
            if entry.job.state == State::Waiting {
                entry.job.state = State::Running;
                entry.since = None;
                occupied += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests;
