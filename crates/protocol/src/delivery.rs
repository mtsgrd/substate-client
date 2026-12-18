//! Coalesce tool notifications separately from the service's durable cursor.
//! A tool receives one content-free nudge to read the current state. An agent
//! may read directly during a busy turn before the queued nudge is consumed.
mod coalesce;
pub use coalesce::coalesce;

use crate::diagnostics::Event;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct WakeQueue {
    latest: u64,
    confirmed: u64,
    outstanding: bool,
}

impl WakeQueue {
    pub fn pending(&self) -> bool {
        self.outstanding
    }

    /// Record the high-water mark of an actionable batch. Only a successful
    /// enqueue counts as queued. The caller can retry failed sends.
    pub fn offer<E>(
        &mut self,
        position: u64,
        enqueue: impl FnOnce() -> Result<(), E>,
    ) -> Result<Option<Event>, E> {
        self.latest = self.latest.max(position);
        if self.outstanding || self.latest <= self.confirmed {
            return Ok(None);
        }
        enqueue()?;
        self.outstanding = true;
        Ok(Some(Event::Queued))
    }

    /// Called only when the tool consumes a queued nudge. No read is needed
    /// when a direct check already caught up. Read from the durable cursor.
    pub fn receive(&mut self) -> Option<Event> {
        if !std::mem::take(&mut self.outstanding) || self.latest <= self.confirmed {
            return None;
        }
        Some(Event::Received)
    }

    /// Successful reads may happen independently of the notification channel.
    /// They cannot retract a nudge still sitting in a tool's queue.
    pub fn confirm(&mut self, position: u64) {
        self.confirmed = self.confirmed.max(position);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_nudge_covers_a_busy_turn_and_direct_reads_do_not_rearm_it() {
        let mut queue = WakeQueue::default();
        let mut sent = 0;
        for pos in 1..=7 {
            let event = queue
                .offer(pos, || {
                    sent += 1;
                    Ok::<_, ()>(())
                })
                .unwrap();
            assert_eq!(event, (pos == 1).then_some(Event::Queued));
            if pos == 3 {
                queue.confirm(pos);
            }
        }
        assert_eq!(sent, 1);
        assert_eq!(queue.receive(), Some(Event::Received));
        queue.confirm(7);
        assert_eq!(queue.offer(7, || Ok::<_, ()>(())).unwrap(), None);
        assert_eq!(
            queue.offer(8, || Ok::<_, ()>(())).unwrap(),
            Some(Event::Queued)
        );
    }

    #[test]
    fn stale_nudges_are_silent_and_failed_enqueues_are_retryable() {
        let mut queue = WakeQueue::default();
        assert_eq!(queue.offer(12, || Err("offline")), Err("offline"));
        assert_eq!(
            queue.offer(12, || Ok::<_, ()>(())).unwrap(),
            Some(Event::Queued)
        );
        queue.confirm(12);
        assert_eq!(queue.receive(), None);
        assert_eq!(
            queue.offer(13, || Ok::<_, ()>(())).unwrap(),
            Some(Event::Queued)
        );
    }
}
