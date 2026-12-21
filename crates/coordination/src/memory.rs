//! The coordinator as a [Service] in one process, with no database. The
//! caller is trusted to pass only its own verified registration, so use it
//! for one person's sessions on one computer and for fixtures.
use crate::{
    Coordinator,
    keys::{Context, Store},
};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use substate_protocol::{
    Advice, Audience, Batch, Registration, ReportId, Scope, Service, SessionId, Signal, WorkingSet,
    github, keys,
};

pub struct Memory {
    streams: BTreeMap<Scope, Stream>,
    clock: fn() -> u64,
}

impl Default for Memory {
    fn default() -> Self {
        Self::with_clock(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs())
        })
    }
}

#[derive(Default)]
struct Stream {
    position: u64,
    coordinator: Coordinator,
    inbox: BTreeMap<SessionId, Vec<Signal>>,
    accepted: BTreeMap<(SessionId, ReportId), (u64, WorkingSet)>,
    // The latest snapshot of each session that has reported and not ended.
    active: BTreeMap<SessionId, WorkingSet>,
    keys: Store,
}

impl Stream {
    fn deliver(&mut self, signals: Vec<(SessionId, Signal)>) {
        for (recipient, signal) in signals {
            self.inbox.entry(recipient).or_default().push(signal);
        }
    }
}

fn personal(actor: &Registration) -> Result<&Scope, &'static str> {
    match &actor.scope.audience {
        Audience::Personal(id) if id == &actor.person => Ok(&actor.scope),
        _ => Err("in-memory service supports only the caller's personal scope"),
    }
}

pub const REUSED_REPORT: &str = "report ID reused with different work";
const EXHAUSTED: &str = "stream exhausted";

/// Answer a repeated report ID with its first position, never new work.
pub fn retry(position: u64, accepted: &WorkingSet, work: &WorkingSet) -> Result<u64, &'static str> {
    if accepted != work {
        return Err(REUSED_REPORT);
    }
    Ok(position)
}

/// The event ID for work removed at a position without a report of its own.
pub fn expiry_report(position: u64) -> ReportId {
    ReportId(format!("expiry/{position}"))
}

/// Keep notes in stream order, but only release them behind a wake.
pub fn batch(
    position: u64,
    signals: Vec<Signal>,
    notices: Vec<github::Notice>,
    keys: Vec<keys::Notice>,
    routes: Vec<substate_protocol::routing::Notice>,
) -> Option<Batch> {
    let mut signals = substate_protocol::delivery::coalesce(signals);
    signals.sort_by_key(|s| s.advice == Advice::Note);
    (!keys.is_empty()
        || routes.iter().any(|route| route.reason.wakes())
        || notices.iter().any(|notice| notice.wake)
        || signals.first().is_some_and(|s| s.advice != Advice::Note))
    .then_some(Batch {
        routes,
        position,
        signals,
        notices,
        keys,
    })
}

impl Memory {
    /// Seconds since the Unix epoch, for lease terms and status sources.
    pub fn with_clock(clock: fn() -> u64) -> Self {
        Self {
            streams: BTreeMap::new(),
            clock,
        }
    }
}

impl Service for Memory {
    fn keys(
        &mut self,
        actor: &Registration,
        operation: keys::Operation,
    ) -> Result<Vec<keys::Record>, &'static str> {
        let now = (self.clock)();
        let stream = self.streams.entry(personal(actor)?.clone()).or_default();
        let session = &actor.session;
        let position = stream.position.checked_add(1).ok_or(EXHAUSTED)?;
        if matches!(operation, keys::Operation::End) {
            // A repeated End finds nothing to retire and takes no position.
            if stream.active.remove(session).is_none() {
                return Ok(vec![]);
            }
            let cleared = stream
                .coordinator
                .expire(session, position, expiry_report(position));
            stream.deliver(cleared);
            // Nothing can retry a report in this process once its session
            // has ended, and a session that returns reports fresh work.
            stream.accepted.retain(|(id, _), _| id != session);
            stream.inbox.remove(session);
            stream.position = position;
        }
        let ctx = Context {
            now,
            position,
            active: &stream.active,
        };
        let records = stream.keys.apply(session, operation, &ctx)?;
        stream.keys.reflect_sessions(&ctx);
        // The store decides whether the operation advanced the stream, so a
        // read with no change takes no position.
        if stream.keys.position() == position {
            stream.position = position;
        }
        Ok(records)
    }

    fn report(&mut self, actor: &Registration, work: WorkingSet) -> Result<u64, &'static str> {
        work.validate()?;
        let now = (self.clock)();
        let stream = self.streams.entry(personal(actor)?.clone()).or_default();
        let key = (actor.session.clone(), work.report.clone());
        if let Some((position, accepted)) = stream.accepted.get(&key) {
            return retry(*position, accepted, &work);
        }
        let position = stream.position.checked_add(1).ok_or(EXHAUSTED)?;
        stream.position = position;

        stream.accepted.insert(key, (position, work.clone()));
        stream.active.insert(actor.session.clone(), work.clone());
        let signals = stream.coordinator.apply(&actor.session, position, work);
        stream.deliver(signals);
        // The built-in session keys follow the work, at the report's position.
        let ctx = Context {
            now,
            position,
            active: &stream.active,
        };
        stream.keys.reflect_sessions(&ctx);
        Ok(position)
    }

    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str> {
        let Some(stream) = self.streams.get(personal(actor)?) else {
            return Ok(None);
        };
        let signals = stream
            .inbox
            .get(&actor.session)
            .into_iter()
            .flatten()
            .filter(|s| s.position > after)
            .cloned()
            .collect();
        let keys = stream.keys.notices(&actor.session, after);
        Ok(batch(stream.position, signals, vec![], keys, vec![]))
    }
}

#[cfg(test)]
mod tests;
