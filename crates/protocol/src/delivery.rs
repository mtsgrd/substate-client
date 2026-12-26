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
    fn offer(queue: &mut WakeQueue, position: u64) -> Option<Event> {
        queue.offer(position, || Ok::<_, ()>(())).unwrap()
    }

    #[test]
    fn one_nudge_covers_a_busy_turn_and_direct_reads_do_not_rearm_it() {
        let (mut queue, mut sent) = (WakeQueue::default(), vec![]);
        for position in 1..=7 {
            let nudge = || {
                sent.push(position);
                Ok::<_, ()>(())
            };
            queue.offer(position, nudge).unwrap();
            queue.confirm(position.min(3));
        }
        assert_eq!((sent, queue.receive()), (vec![1], Some(Event::Received)));
    }

    #[test]
    fn a_received_nudge_makes_way_for_one_about_later_news() {
        let mut queue = WakeQueue::default();
        offer(&mut queue, 7);
        queue.receive();
        queue.confirm(7);
        let nudges = [7, 8].map(|position| offer(&mut queue, position));
        assert_eq!(nudges, [None, Some(Event::Queued)]);
    }

    #[test]
    fn a_failed_enqueue_can_be_retried() {
        let mut queue = WakeQueue::default();
        let failed = queue.offer(12, || Err("offline"));
        let retried = offer(&mut queue, 12);
        assert_eq!((failed, retried), (Err("offline"), Some(Event::Queued)));
    }

    #[test]
    fn a_nudge_about_news_already_read_is_silent() {
        let mut queue = WakeQueue::default();
        offer(&mut queue, 12);
        queue.confirm(12);
        let (stale, next) = (queue.receive(), offer(&mut queue, 13));
        assert_eq!((stale, next), (None, Some(Event::Queued)));
    }
}
