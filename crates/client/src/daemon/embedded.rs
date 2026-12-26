//! Local writes and observers run on the daemon thread. Coalesce their
//! invalidations until the next delivery pass, with no background reader.
use super::{Connection, Peer};
use std::time::Duration;
use substate_coordination::Memory;
use substate_protocol::{
    Batch, Registration, Service, WorkingSet,
    keys::{Operation, Record},
};

#[derive(Default)]
pub(super) struct Local {
    memory: Memory,
    changed: bool,
    status_changed: bool,
}

impl Connection for Local {
    fn notify_viewers(&mut self, peers: &[Peer]) {
        if std::mem::take(&mut self.status_changed) {
            for peer in peers.iter().filter(|p| p.viewer.is_some()) {
                peer.notify();
            }
        }
    }

    fn take_changes(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn expire_keys(&mut self) {
        if self.memory.expire() {
            self.status_changed = true;
            self.changed = true;
        }
    }

    fn next_expiry(&self) -> Option<Duration> {
        self.memory.next_expiry().map(Duration::from_secs)
    }
}

impl Service for Local {
    fn report(&mut self, actor: &Registration, work: WorkingSet) -> Result<u64, &'static str> {
        let position = self.memory.report(actor, work)?;
        self.changed = true;
        Ok(position)
    }

    fn keys(&mut self, actor: &Registration, op: Operation) -> Result<Vec<Record>, &'static str> {
        // A read never schedules another pass.
        let write = !matches!(op, Operation::State { .. } | Operation::Subscribe { .. });
        let setting = matches!(op, Operation::Set { .. });
        let result = self.memory.keys(actor, op)?;
        self.status_changed |= setting;
        self.changed |= write;
        Ok(result)
    }

    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str> {
        self.memory.wait(actor, after)
    }
}
