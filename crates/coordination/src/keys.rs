//! Shared keys for one authorised stream. The service supplies the time,
//! active sessions and next position under its stream lock.
mod lease;

use lease::Lease;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use substate_protocol::keys::{Kind, Notice, Operation, Record, Source, Writer};
use substate_protocol::{SessionId, WorkingSet};

/// The caller counts these separately from other refused operations.
pub const STALE: &str = "stale version";
/// A reservation requires a separate, explicit resource creation.
pub const UNKNOWN_RESOURCE: &str = "unknown resource";

/// How holdings changed hands in the operations applied to this value.
/// Never stored with the keys.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Handoffs {
    pub granted: u64,
    pub released: u64,
    /// The holder stopped renewing within its term.
    pub expired: u64,
    /// The holder reached the occupancy limit while others waited.
    pub displaced: u64,
    /// The holder's session was no longer active.
    pub inactive: u64,
}

pub struct Context<'a> {
    pub now: u64,
    pub position: u64,
    pub active: &'a BTreeMap<SessionId, WorkingSet>,
}

impl Context<'_> {
    fn source(&self, kind: Writer, id: &str) -> Source {
        Source {
            kind,
            id: id.into(),
            at: self.now,
        }
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Store {
    entries: BTreeMap<String, Entry>,
    // PostgreSQL persists each app record separately. Legacy snapshots, advice
    // and dashboard history must never include these payloads.
    #[serde(skip)]
    values: BTreeMap<String, Record>,
    subscriptions: BTreeMap<SessionId, BTreeSet<String>>,
    position: u64,
    #[serde(skip)]
    handoffs: Handoffs,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    value: Value,
    version: u64,
    position: u64,
    source: Source,
    changed: BTreeSet<SessionId>,
    // A grant remains actionable across other sessions joining the queue.
    // Keep only the latest transition for each participant.
    handoffs: BTreeMap<SessionId, (u64, Kind)>,
}

#[derive(Clone, Serialize, Deserialize)]
enum Value {
    Custom {
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        detail: Option<String>,
        link: Option<String>,
        paths: Vec<String>,
    },
    Lease(Lease),
}

impl Entry {
    fn status(&self) -> &str {
        match &self.value {
            Value::Custom { status, .. } => status,
            Value::Lease(lease) => lease.status(),
        }
    }

    fn record(&self, key: &str, actor: Option<&SessionId>) -> Record {
        let mut record = Record {
            value: None,
            key: key.into(),
            status: self.status().into(),
            commit: None,
            detail: None,
            link: None,
            paths: Vec::new(),
            holders: Vec::new(),
            queue: Vec::new(),
            resource_created: false,
            slots: 0,
            term: 0,
            version: self.version,
            position: self.position,
            source: self.source.clone(),
        };
        match &self.value {
            Value::Custom {
                commit,
                detail,
                link,
                paths,
                ..
            } => {
                record.commit.clone_from(commit);
                record.detail.clone_from(detail);
                record.link.clone_from(link);
                record.paths.clone_from(paths);
            }
            Value::Lease(lease) => {
                record.holders = lease.holders().cloned().collect();
                record.queue = lease.queue().cloned().collect();
                record.resource_created = lease.resource_created;
                record.detail.clone_from(&lease.detail);
                record.slots = lease.slots;
                record.term = lease.term(actor);
            }
        }
        record
    }

    fn notice(&self, key: &str, id: &SessionId, after: u64) -> Option<Notice> {
        if self.position <= after {
            return None;
        }
        let (position, kind) = match self.handoffs.get(id) {
            Some(&(position, kind)) if position > after => (position, kind),
            _ if self.changed.contains(id) => (self.position, Kind::Changed),
            _ => return None,
        };
        Some(Notice {
            position,
            key: key.into(),
            status: self.status().into(),
            kind,
        })
    }
}

impl Store {
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Explicit subscriptions survive the wait command until replaced or retired.
    pub fn into_subscriptions(self) -> BTreeMap<SessionId, BTreeSet<String>> {
        self.subscriptions
    }

    pub fn handoffs(&self) -> Handoffs {
        self.handoffs
    }

    pub fn notices(&self, id: &SessionId, after: u64) -> Vec<Notice> {
        let mut pending: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| entry.notice(key, id, after))
            .collect();
        pending.sort_by_key(|notice| notice.position);
        pending
    }

    /// Exact status reads need neither the lease clock nor the active worktrees.
    pub fn status_key(op: &Operation) -> Option<&str> {
        match op {
            Operation::State { key: Some(key) } if !key.starts_with("lease/") => Some(key),
            _ => None,
        }
    }

    /// The caller validates the operation before reading the committed snapshot.
    pub fn status(&self, key: &str) -> Vec<Record> {
        self.entries
            .get(key)
            .map(|entry| entry.record(key, None))
            .into_iter()
            .collect()
    }

    pub fn statuses(&self) -> impl Iterator<Item = Record> {
        self.entries
            .iter()
            .filter(|(k, _)| !k.starts_with("lease/"))
            .map(|(k, e)| e.record(k, None))
    }

    pub fn restore_app_record(&mut self, record: Record) {
        self.values.insert(record.key.clone(), record);
    }

    pub fn app_record(&self, key: &str) -> Result<Option<&Record>, &'static str> {
        if self.entries.contains_key(key) {
            return Err("key already stores a status");
        }
        Ok(self.values.get(key))
    }

    fn write_app(
        &mut self,
        actor: &SessionId,
        key: String,
        value: Option<substate_protocol::keys::AppValue>,
        expected: Option<u64>,
        ctx: &Context<'_>,
    ) -> Result<Vec<Record>, &'static str> {
        let prior = self.app_record(&key)?;
        let version = prior.map_or(0, |r| r.version);
        if expected.is_some_and(|v| v != version) {
            return Err(STALE);
        }
        if value.is_none() && prior.is_none_or(|r| r.value.is_none()) {
            return Err("no value to delete");
        }
        let record = Record {
            key,
            status: if value.is_some() {
                "present"
            } else {
                "deleted"
            }
            .into(),
            value,
            version: version.checked_add(1).ok_or("version exhausted")?,
            position: ctx.position,
            source: ctx.source(Writer::Session, &actor.0),
            commit: None,
            detail: None,
            link: None,
            paths: vec![],
            holders: vec![],
            queue: vec![],
            resource_created: false,
            slots: 0,
            term: 0,
        };
        self.position = ctx.position;
        self.restore_app_record(record.clone());
        Ok(vec![record])
    }

    pub fn apply(
        &mut self,
        actor: &SessionId,
        op: Operation,
        ctx: &Context<'_>,
    ) -> Result<Vec<Record>, &'static str> {
        op.validate()?;
        if let Some(key) = Self::status_key(&op) {
            return Ok(self.status(key));
        }
        match op {
            Operation::Get { key } => Ok(self.app_record(&key)?.cloned().into_iter().collect()),
            Operation::State { key } => {
                self.sweep(ctx);
                Ok(self
                    .entries
                    .iter()
                    .filter(|(k, _)| key.as_ref().is_none_or(|key| key == *k))
                    .map(|(k, entry)| entry.record(k, Some(actor)))
                    .collect())
            }
            Operation::End => {
                self.subscriptions.remove(actor);
                for entry in self.entries.values_mut() {
                    entry.changed.remove(actor);
                    entry.handoffs.remove(actor);
                }
                self.position = ctx.position;
                self.sweep_except(ctx, Some(actor));
                Ok(Vec::new())
            }
            _ if !ctx.active.contains_key(actor) => Err("inactive session"),
            Operation::Put {
                key,
                value,
                if_version,
            } => self.write_app(actor, key, Some(value), if_version, ctx),
            Operation::Delete { key, if_version } => {
                self.write_app(actor, key, None, if_version, ctx)
            }
            Operation::Subscribe { keys } => {
                self.subscriptions
                    .insert(actor.clone(), keys.into_iter().collect());
                self.position = ctx.position;
                Ok(Vec::new())
            }
            Operation::Set { .. } => self.set(ctx.source(Writer::Session, &actor.0), op, ctx),
            Operation::Renew => Ok(self.renew(actor, ctx)),
            Operation::CreateResource { key, slots, detail } => {
                let key = format!("lease/{key}");
                let next = Lease::create(self.lease(&key), slots, detail, ctx)?;
                Ok(vec![self.update_lease(&key, next, actor, ctx)])
            }
            Operation::Take {
                key,
                wait,
                term,
                slots,
            } => {
                let key = format!("lease/{key}");
                let mut next = self
                    .lease(&key)
                    .filter(|lease| lease.resource_created)
                    .ok_or(UNKNOWN_RESOURCE)?
                    .clone();
                next.reconcile(ctx, None);
                next.take(actor, wait, term, slots, ctx.now)?;
                Ok(vec![self.update_lease(&key, next, actor, ctx)])
            }
            Operation::Release { key } => {
                let key = format!("lease/{key}");
                let mut next = self.lease(&key).ok_or("unknown lease")?.clone();
                next.release(actor, ctx)?;
                Ok(vec![self.update_lease(&key, next, actor, ctx)])
            }
        }
    }

    /// `built` is the branch and commit the sender says its result came from.
    /// The one session there hears the result without watching the key.
    pub fn webhook(
        &mut self,
        source: &str,
        op: Operation,
        built: Option<(&str, &str)>,
        ctx: &Context<'_>,
    ) -> Result<Vec<Record>, &'static str> {
        op.validate()?;
        let owner = built
            .and_then(|(branch, head)| crate::routing::owner(branch, head, ctx.active))
            .cloned();
        let records = self.set(ctx.source(Writer::Webhook, source), op, ctx)?;
        if let (Some(owner), Some(record)) = (owner, records.first())
            && let Some(entry) = self.entries.get_mut(&record.key)
        {
            entry.changed.insert(owner);
        }
        Ok(records)
    }

    fn set(
        &mut self,
        source: Source,
        op: Operation,
        ctx: &Context<'_>,
    ) -> Result<Vec<Record>, &'static str> {
        let Operation::Set {
            key,
            status,
            commit,
            detail,
            link,
            paths,
            if_version,
        } = op
        else {
            return Err("webhook requires set");
        };
        if self.values.contains_key(&key) {
            return Err("key already stores an application value");
        }
        let version = self.entries.get(&key).map_or(0, |entry| entry.version);
        if if_version.is_some_and(|expected| expected != version) {
            return Err(STALE);
        }
        self.publish(
            &key,
            Value::Custom {
                status,
                commit,
                detail,
                link,
                paths,
            },
            source,
            ctx,
        );
        Ok(vec![self.entries[&key].record(&key, None)])
    }

    fn lease(&self, key: &str) -> Option<&Lease> {
        match &self.entries.get(key)?.value {
            Value::Lease(lease) => Some(lease),
            Value::Custom { .. } => None,
        }
    }

    // Refresh only the private deadline. A renewal does not change the
    // public record, displace a pending wake or signal subscribers.
    fn renew(&mut self, actor: &SessionId, ctx: &Context<'_>) -> Vec<Record> {
        self.sweep(ctx);
        let mut records = Vec::new();
        for (key, entry) in &mut self.entries {
            if let Value::Lease(lease) = &mut entry.value
                && lease.renew(actor, ctx.now)
            {
                self.position = ctx.position;
                records.push(entry.record(key, Some(actor)));
            }
        }
        records
    }

    pub fn sweep(&mut self, ctx: &Context<'_>) {
        self.sweep_except(ctx, None);
    }

    fn sweep_except(&mut self, ctx: &Context<'_>, end: Option<&SessionId>) {
        let changes: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| {
                let Value::Lease(old) = &entry.value else {
                    return None;
                };
                let mut next = old.clone();
                next.reconcile(ctx, end);
                if old == &next {
                    return None;
                }
                let source = if let Some(id) = end.filter(|id| old.contains(id)) {
                    ctx.source(Writer::Session, &id.0)
                } else {
                    ctx.source(Writer::Service, "expiry")
                };
                Some((key.clone(), next, source))
            })
            .collect();
        for (key, next, source) in changes {
            self.publish(&key, Value::Lease(next), source, ctx);
        }
    }

    fn update_lease(
        &mut self,
        key: &str,
        next: Lease,
        actor: &SessionId,
        ctx: &Context<'_>,
    ) -> Record {
        if self.lease(key) != Some(&next) {
            self.publish(
                key,
                Value::Lease(next),
                ctx.source(Writer::Session, &actor.0),
                ctx,
            );
        }
        self.entries[key].record(key, Some(actor))
    }

    fn publish(&mut self, key: &str, value: Value, source: Source, ctx: &Context<'_>) {
        let own = |id: &SessionId| source.kind == Writer::Session && source.id == id.0;
        let mut changed = BTreeSet::new();
        for (id, work) in ctx.active {
            let matching = matches!(&value, Value::Custom { paths, .. }
                if paths.iter().any(|path| work.files.contains_key(path)));
            if !own(id)
                && (matching
                    || self
                        .subscriptions
                        .get(id)
                        .is_some_and(|keys| keys.contains(key)))
            {
                changed.insert(id.clone());
            }
        }
        let old = self.entries.remove(key);
        let version = old.as_ref().map_or(1, |entry| entry.version + 1);
        let mut handoffs = BTreeMap::new();
        if let Some(Entry {
            value: Value::Lease(prior),
            handoffs: pending,
            ..
        }) = old
            && let Value::Lease(next) = &value
        {
            handoffs = pending;
            let before: BTreeSet<_> = prior.holders().collect();
            let after: BTreeSet<_> = next.holders().collect();
            for &id in before.symmetric_difference(&after) {
                let count = &mut self.handoffs;
                let (kind, total) = if after.contains(id) {
                    (Kind::Granted, &mut count.granted)
                } else if own(id) {
                    (Kind::Lost, &mut count.released)
                } else if !ctx.active.contains_key(id) {
                    (Kind::Lost, &mut count.inactive)
                } else if prior.live(id, ctx.now) {
                    (Kind::Lost, &mut count.displaced)
                } else {
                    (Kind::Lost, &mut count.expired)
                };
                *total += 1;
                if own(id) {
                    handoffs.remove(id);
                } else {
                    handoffs.insert(id.clone(), (ctx.position, kind));
                }
            }
        }
        self.position = ctx.position;
        self.entries.insert(
            key.into(),
            Entry {
                value,
                version,
                position: ctx.position,
                source,
                changed,
                handoffs,
            },
        );
    }
}

#[cfg(test)]
mod tests;
