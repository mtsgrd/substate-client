//! The coordinator as a [Service] in one process, with no database. The
//! caller is trusted to pass only its own verified registration, so use it
//! for one person's sessions on one computer and for fixtures.
use crate::{
    Coordinator,
    keys::{Context, Store},
};
use std::collections::BTreeMap;
use substate_protocol::{
    Audience, Batch, Registration, ReportId, Scope, Service, SessionId, Told, WorkingSet, keys,
};

pub struct Memory {
    streams: BTreeMap<Scope, Stream>,
    clock: fn() -> u64,
}

impl Default for Memory {
    fn default() -> Self {
        Self::with_clock(substate_protocol::now)
    }
}

#[derive(Default)]
struct Stream {
    position: u64,
    coordinator: Coordinator,
    accepted: BTreeMap<(SessionId, ReportId), (u64, WorkingSet)>,
    // The latest snapshot of each session that has reported and not ended.
    active: BTreeMap<SessionId, WorkingSet>,
    keys: Store,
}

/// What each recipient is told, kept in its own keys: each item made a [`Told`] by `kind`,
/// such as [`Told::Advice`] or [`Told::GitHub`].
pub fn told<T>(items: Vec<(SessionId, T)>, kind: fn(T) -> Told) -> BTreeMap<SessionId, Vec<Told>> {
    let mut told = BTreeMap::<_, Vec<_>>::new();
    for (recipient, item) in items {
        told.entry(recipient).or_default().push(kind(item));
    }
    told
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

/// The keys that changed for a session, released only behind a wake: notes
/// ride along with the next change.
#[must_use]
pub fn batch(position: u64, keys: Vec<keys::Notice>) -> Option<Batch> {
    let failures = vec![];
    let batch = Batch {
        keys,
        position,
        failures,
    };
    batch.wakes().then_some(batch)
}

impl Memory {
    /// Seconds since the Unix epoch, for lease terms and status sources.
    pub fn with_clock(clock: fn() -> u64) -> Self {
        Self {
            streams: BTreeMap::new(),
            clock,
        }
    }

    /// Seconds until the next key expires.
    pub fn next_expiry(&self) -> Option<u64> {
        let next = self.streams.values().filter_map(|s| s.keys.next_expiry());
        next.min().map(|at| at.saturating_sub((self.clock)()))
    }

    /// Clear the keys whose time is up. Whether any were.
    pub fn expire(&mut self) -> bool {
        let now = (self.clock)();
        let mut expired = false;
        for stream in self.streams.values_mut() {
            let next = stream.keys.next_expiry();
            let Some(position) = stream.position.checked_add(1) else {
                continue;
            };
            if next.is_none_or(|at| at > now) {
                continue;
            }
            let ctx = Context {
                now,
                position,
                active: &stream.active,
            };
            stream.keys.expire(&ctx);
            stream.position = position;
            expired = true;
        }
        expired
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
        let mut cleared = Vec::new();
        if matches!(operation, keys::Operation::End) {
            // A repeated End finds nothing to retire and takes no position.
            if stream.active.remove(session).is_none() {
                return Ok(vec![]);
            }
            cleared = stream
                .coordinator
                .expire(session, position, expiry_report(position));
            // Nothing can retry a report in this process once its session
            // has ended, and a session that returns reports fresh work.
            stream.accepted.retain(|(id, _), _| id != session);
            stream.position = position;
        }
        let ctx = Context {
            now,
            position,
            active: &stream.active,
        };
        let landing = crate::github::reported_landing(&operation);
        let records = stream.keys.apply(session, operation, &ctx)?;
        stream.keys.tell(told(cleared, Told::Advice), &ctx);
        if let Some((branch, commit)) = &landing {
            let (notices, heads) =
                crate::github::reported(&stream.active, (branch, commit), position);
            stream.keys.reflect(keys::HEADS, heads, &ctx);
            stream.keys.tell(told(notices, Told::GitHub), &ctx);
        }
        stream.keys.reflect_sessions(&ctx);
        stream.keys.date_landings();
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
        if let Some(latest) = stream.active.get(&actor.session)
            && work.repeats(latest)
            && let Some((position, _)) = stream
                .accepted
                .get(&(actor.session.clone(), latest.report.clone()))
        {
            return Ok(*position);
        }
        let position = stream.position.checked_add(1).ok_or(EXHAUSTED)?;
        stream.position = position;

        stream.accepted.insert(key, (position, work.clone()));
        stream.active.insert(actor.session.clone(), work.clone());
        let signals = stream.coordinator.apply(&actor.session, position, work);
        // The built-in session keys follow the work, at the report's
        // position, and each recipient's advice goes in its own.
        let ctx = Context {
            now,
            position,
            active: &stream.active,
        };
        stream.keys.reflect_sessions(&ctx);
        stream.keys.tell(told(signals, Told::Advice), &ctx);
        Ok(position)
    }

    fn wait(&self, actor: &Registration, after: u64) -> Result<Option<Batch>, &'static str> {
        let Some(stream) = self.streams.get(personal(actor)?) else {
            return Ok(None);
        };
        let keys = stream.keys.notices(&actor.session, after);
        Ok(batch(stream.position, keys))
    }
}

#[cfg(test)]
mod tests;
