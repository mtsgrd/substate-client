//! FIFO admission for one authenticated workspace. Unlike an advisory lease,
//! a job can outlive its connection. Its place has no expiry.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use substate_protocol::{
    MachineId,
    groups::{Group, Job, Request, State},
};

pub const DENIED: &str = "access denied";
pub const UNKNOWN_GROUP: &str = "unknown group";
pub const UNKNOWN_JOB: &str = "unknown job";

// Bound both the durable snapshot and the response to a list request.
const MAX_GROUPS: usize = 128;
const MAX_JOBS: usize = 1024;

#[derive(Default, Serialize, Deserialize)]
pub struct Workspace {
    groups: BTreeMap<String, Queue>,
}

#[derive(Serialize, Deserialize)]
struct Queue {
    limit: u32,
    detail: Option<String>,
    // Running and uncertain jobs occupy the prefix. Waiters follow in order.
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    job: Job,
    machine: MachineId,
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
                detail: queue.detail.clone(),
                jobs: queue.entries.iter().map(|e| e.job.clone()).collect(),
            })
            .collect()
    }

    fn queue(&mut self, name: &str) -> Result<&mut Queue, &'static str> {
        self.groups.get_mut(name).ok_or(UNKNOWN_GROUP)
    }

    pub fn apply(&mut self, machine: &MachineId, request: &Request) -> Result<(), &'static str> {
        request.validate()?;
        match request {
            Request::List => {}
            Request::Create {
                name,
                limit,
                detail,
            } => {
                if self.groups.contains_key(name) {
                    return Err("group already exists");
                }
                if self.groups.len() >= MAX_GROUPS {
                    return Err("too many groups");
                }
                self.groups.insert(
                    name.clone(),
                    Queue {
                        limit: *limit,
                        detail: detail.clone(),
                        entries: Vec::new(),
                    },
                );
            }
            Request::Run { name, job } => {
                if !self.groups.contains_key(name) {
                    return Err(UNKNOWN_GROUP);
                }
                let mut count = 0;
                for queue in self.groups.values() {
                    if queue.entries.iter().any(|e| e.job.id == *job) {
                        return Err("duplicate job");
                    }
                    count += queue.entries.len();
                }
                if count >= MAX_JOBS {
                    return Err("group full");
                }
                let queue = self.queue(name)?;
                let state = if queue.entries.len() < queue.limit as usize {
                    State::Running
                } else {
                    State::Waiting
                };
                queue.entries.push(Entry {
                    job: Job {
                        id: job.clone(),
                        state,
                    },
                    machine: machine.clone(),
                });
            }
            Request::Finish { name, job } | Request::Resolve { name, job } => {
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
                queue.remove(index);
            }
        }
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
            _ => queue.remove(index),
        }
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
    }
}

impl Queue {
    fn index(&self, job: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.job.id == job)
    }

    fn remove(&mut self, index: usize) {
        self.entries.remove(index);
        if let Some(next) = self
            .entries
            .iter_mut()
            .take(self.limit as usize)
            .find(|e| e.job.state == State::Waiting)
        {
            next.job.state = State::Running;
        }
    }
}

#[cfg(test)]
mod tests;
