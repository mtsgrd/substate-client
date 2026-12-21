//! Shared keys for one authorised stream. The service supplies the time,
//! active sessions and next position under its stream lock.
pub mod sessions;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use substate_protocol::keys::{
    BUILT_IN, BUILT_IN_SOURCE, BuiltIn, Json, Kind, MAX_RULES, Notice, Operation, RULE_SOURCE,
    Record, Source, Writer, is_pattern, watches,
};
use substate_protocol::{SessionId, Told, WorkingSet};

/// How many things a session's advice or notes key keeps, newest last.
const TOLD: usize = 20;

/// The caller counts these separately from other refused operations.
pub const STALE: &str = "stale version";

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
    /// Derived keys, by the key each one sets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    rules: BTreeMap<String, Rule>,
    subscriptions: BTreeMap<SessionId, BTreeSet<String>>,
    position: u64,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Rule {
    all: BTreeSet<String>,
    is: substate_protocol::keys::Json,
}

impl Rule {
    /// One line for the derived key's detail, so every reader sees why.
    fn detail(&self) -> String {
        let keys: Vec<_> = self.all.iter().map(String::as_str).collect();
        let text = format!(
            "True while {} {} {} for the same commit.",
            keys.join(", "),
            if keys.len() == 1 && !is_pattern(keys[0]) {
                "is"
            } else {
                "are all"
            },
            substate_protocol::keys::label(Some(&self.is)),
        );
        if text.chars().count() > 200 {
            let clipped: String = text.chars().take(199).collect();
            return clipped + "…";
        }
        text
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    value: Value,
    version: u64,
    position: u64,
    source: Source,
    changed: BTreeSet<SessionId>,
    // A session that starts watching is told what the key already holds,
    // once, at the position where it began.
    #[serde(default)]
    introduced: BTreeMap<SessionId, u64>,
    // Sessions this change rides along with, at their next wake.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    noted: BTreeSet<SessionId>,
    // On a session's advice or notes key, the session it tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tells: Option<SessionId>,
}

#[derive(Clone, Serialize, Deserialize)]
enum Value {
    Custom {
        // Stores written before values were JSON call this a status.
        #[serde(alias = "status")]
        value: substate_protocol::keys::Json,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        detail: Option<String>,
        link: Option<String>,
        paths: Vec<String>,
    },
    /// A reservation from before 0.5.0, kept as it was stored. Nothing reads
    /// or lists it, and nothing can make another.
    Lease(Json),
}

impl Entry {
    /// Whether this is a key anyone can read: not an old reservation.
    fn kept(&self) -> bool {
        matches!(self.value, Value::Custom { .. })
    }

    fn status(&self) -> String {
        if self.tells.is_some() {
            return Told::status(&self.told());
        }
        match &self.value {
            Value::Custom { value, .. } => substate_protocol::keys::label(Some(value)),
            Value::Lease(_) => String::new(),
        }
    }

    fn record(&self, key: &str) -> Record {
        let mut record = Record {
            value: None,
            key: key.into(),
            status: self.status(),
            commit: None,
            detail: None,
            link: None,
            paths: Vec::new(),
            version: self.version,
            position: self.position,
            source: self.source.clone(),
        };
        if let Value::Custom {
            value,
            commit,
            detail,
            link,
            paths,
        } = &self.value
        {
            record.value = (!value.is_null()).then(|| value.clone());
            record.commit.clone_from(commit);
            record.detail.clone_from(detail);
            record.link.clone_from(link);
            record.paths.clone_from(paths);
        }
        record
    }

    fn notice(&self, key: &str, id: &SessionId, after: u64) -> Option<Notice> {
        let introduced = self.introduced.get(id).filter(|&&at| at > after);
        if self.position <= after && introduced.is_none() {
            return None;
        }
        let fresh = self.position > after;
        let (position, kind) = if fresh && self.changed.contains(id) {
            (self.position, Kind::Changed)
        } else if fresh && self.noted.contains(id) {
            (self.position, Kind::Noted)
        } else {
            (*introduced?, Kind::Changed)
        };
        let told = if self.tells.as_ref() == Some(id) {
            coalesce(self.told(), after)
        } else {
            Vec::new()
        };
        let commit = match &self.value {
            Value::Custom { commit, .. } => commit.clone(),
            Value::Lease(_) => None,
        };
        Some(Notice {
            position,
            key: key.into(),
            status: self.status(),
            kind,
            commit,
            told,
        })
    }

    /// What an advice or notes key holds, oldest first.
    fn told(&self) -> Vec<Told> {
        match &self.value {
            Value::Custom { value, .. } => Told::list(value),
            Value::Lease(_) => Vec::new(),
        }
    }
}

/// What a session has not yet been told, with superseded advice merged as
/// a wake always has.
fn coalesce(told: Vec<Told>, after: u64) -> Vec<Told> {
    let (mut signals, mut github) = (Vec::new(), Vec::new());
    for told in told.into_iter().filter(|told| told.position() > after) {
        match told {
            Told::Advice(signal) => signals.push(signal),
            Told::GitHub(notice) => github.push(Told::GitHub(notice)),
        }
    }
    let mut out: Vec<Told> = substate_protocol::delivery::coalesce(signals)
        .into_iter()
        .map(Told::Advice)
        .chain(github)
        .collect();
    out.sort_by_key(Told::position);
    out
}

impl Store {
    pub fn position(&self) -> u64 {
        self.position
    }

    /// What each session watches. Watches add up until the session ends.
    pub fn into_subscriptions(self) -> BTreeMap<SessionId, BTreeSet<String>> {
        self.subscriptions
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

    /// Reading one key needs neither the clock nor the active worktrees.
    pub fn status_key(op: &Operation) -> Option<&str> {
        match op {
            Operation::State { key: Some(key) } => Some(key),
            _ => None,
        }
    }

    /// The caller validates the operation before reading the committed snapshot.
    pub fn status(&self, key: &str) -> Vec<Record> {
        // A listing leaves cleared keys out. Reading one key by name still
        // gives its version, for a conditional set.
        if is_pattern(key) {
            return self
                .statuses()
                .filter(|record| record.value.is_some() && watches(key, &record.key))
                .collect();
        }
        self.entries
            .get(key)
            .filter(|entry| entry.kept())
            .map(|entry| entry.record(key))
            .into_iter()
            .collect()
    }

    /// Every key's record, cleared ones included.
    pub fn statuses(&self) -> impl Iterator<Item = Record> {
        self.entries
            .iter()
            .filter(|(_, e)| e.kept())
            .map(|(k, e)| e.record(k))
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
            // A listing is the keys people set. Built-in keys are read or
            // watched by name.
            Operation::State { .. } => Ok(self
                .statuses()
                .filter(|record| {
                    record.value.is_some() && !substate_protocol::keys::built_in(&record.key)
                })
                .collect()),
            Operation::End => {
                self.subscriptions.remove(actor);
                for entry in self.entries.values_mut() {
                    entry.changed.remove(actor);
                    entry.introduced.remove(actor);
                    entry.noted.remove(actor);
                }
                self.position = ctx.position;
                Ok(Vec::new())
            }
            _ if !ctx.active.contains_key(actor) => Err("inactive session"),
            // A watch adds to what the session watches. Everything stays
            // watched until the session ends.
            Operation::Subscribe { keys } => {
                let watched = self.subscriptions.entry(actor.clone()).or_default();
                let added: Vec<String> = keys
                    .into_iter()
                    .filter(|key| watched.insert(key.clone()))
                    .collect();
                for pattern in &added {
                    for (key, entry) in &mut self.entries {
                        let own =
                            entry.source.kind == Writer::Session && entry.source.id == actor.0;
                        let cleared =
                            matches!(&entry.value, Value::Custom { value, .. } if value.is_null());
                        if watches(pattern, key) && !own && !cleared {
                            entry.introduced.insert(actor.clone(), ctx.position);
                        }
                    }
                }
                self.position = ctx.position;
                Ok(Vec::new())
            }
            Operation::Set { ref key, .. } if self.rules.contains_key(key) => {
                Err("a rule sets this key")
            }
            Operation::Set { .. } => self.set(ctx.source(Writer::Session, &actor.0), op, ctx),
            Operation::Rule { key, all, is } => self.rule(key, all, is, ctx),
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
        // A deployment's head is a writer's claim, so it must look like one.
        let owner = built
            .filter(|(_, head)| substate_protocol::checks::validate_commit(head).is_ok())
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
            value,
            commit,
            detail,
            link,
            paths,
            if_version,
        } = op
        else {
            return Err("webhook requires set");
        };
        let prior = self.entries.get(&key);
        let version = prior.map_or(0, |entry| entry.version);
        if if_version.is_some_and(|expected| expected != version) {
            return Err(STALE);
        }
        let empty = prior.is_none_or(
            |entry| matches!(&entry.value, Value::Custom { value, .. } if value.is_null()),
        );
        if value.is_null() && empty {
            return Err("no value to clear");
        }
        self.publish(
            &key,
            Value::Custom {
                value,
                commit,
                detail,
                link,
                paths,
            },
            source,
            ctx,
        );
        let record = self.entries[&key].record(&key);
        self.evaluate(ctx);
        Ok(vec![record])
    }

    /// Set, replace or, with nothing to read, remove the rule for a key.
    fn rule(
        &mut self,
        key: String,
        all: Vec<String>,
        is: Json,
        ctx: &Context<'_>,
    ) -> Result<Vec<Record>, &'static str> {
        if all.is_empty() {
            self.rules.remove(&key).ok_or("no rule for this key")?;
            let held = self.entries.get(&key).is_some_and(
                |entry| !matches!(&entry.value, Value::Custom { value, .. } if value.is_null()),
            );
            if held {
                self.derive(&key, Json::Null, None, None, ctx);
            }
        } else {
            if !self.rules.contains_key(&key) && self.rules.len() >= MAX_RULES {
                return Err("too many rules");
            }
            let rule = Rule {
                all: all.into_iter().collect(),
                is,
            };
            self.rules.insert(key.clone(), rule);
            self.evaluate(ctx);
        }
        self.position = ctx.position;
        Ok(self.status(&key))
    }

    /// Keep what each session was told in its own keys: advice in
    /// `substate/sessions/NAME/advice`, which wakes it, and notes in
    /// `.../notes`, which ride along with its next wake. Each keeps the
    /// latest few. A session with no key of its own is told nothing.
    pub fn tell(&mut self, told: BTreeMap<SessionId, Vec<Told>>, ctx: &Context<'_>) {
        let names = sessions::names(ctx.active);
        for (id, entries) in told {
            let Some(name) = names.get(&id) else {
                continue;
            };
            let (advice, notes): (Vec<_>, Vec<_>) = entries.into_iter().partition(Told::wakes);
            for (family, entries) in [("advice", advice), ("notes", notes)] {
                if entries.is_empty() {
                    continue;
                }
                let key = format!("{BUILT_IN}/{}/{name}/{family}", sessions::FAMILY);
                let mut list = self.entries.get(&key).map(Entry::told).unwrap_or_default();
                list.extend(entries);
                let list = list.split_off(list.len().saturating_sub(TOLD));
                let value = Value::Custom {
                    value: Told::value(&list),
                    commit: None,
                    detail: None,
                    link: None,
                    paths: vec![],
                };
                self.publish(
                    &key,
                    value,
                    ctx.source(Writer::Service, BUILT_IN_SOURCE),
                    ctx,
                );
                let entry = self.entries.get_mut(&key).expect("just published");
                entry.tells = Some(id.clone());
                if family == "advice" {
                    entry.changed.insert(id.clone());
                } else {
                    entry.noted.insert(id.clone());
                }
            }
        }
    }

    /// Take back everything GitHub told, as when its access is revoked:
    /// each advice and notes key keeps only the rest, waking no one.
    pub fn forget_github(&mut self, ctx: &Context<'_>) {
        let told: Vec<(String, Vec<Told>)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.tells.is_some())
            .map(|(key, entry)| (key.clone(), entry.told()))
            .filter(|(_, list)| list.iter().any(|told| matches!(told, Told::GitHub(_))))
            .collect();
        for (key, mut list) in told {
            list.retain(|told| !matches!(told, Told::GitHub(_)));
            let value = Value::Custom {
                value: if list.is_empty() {
                    Json::Null
                } else {
                    Told::value(&list)
                },
                commit: None,
                detail: None,
                link: None,
                paths: vec![],
            };
            self.publish(
                &key,
                value,
                ctx.source(Writer::Service, BUILT_IN_SOURCE),
                ctx,
            );
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.changed.clear();
            }
        }
    }

    /// Say who is working, on what and where they meet, from the sessions
    /// active now. A session that ends has its key cleared.
    pub fn reflect_sessions(&mut self, ctx: &Context<'_>) {
        self.reflect(sessions::FAMILY, sessions::project(ctx.active), ctx);
    }

    /// Make the keys under `substate/FAMILY/` say exactly `current`: set the
    /// ones that differ and clear the ones Substate wrote that are no longer
    /// there. A role's definition, which people set, stays. Watchers hear
    /// only what changed. Names that cannot be key words are left out.
    pub fn reflect(&mut self, family: &str, current: BTreeMap<String, BuiltIn>, ctx: &Context<'_>) {
        let prefix = format!("{BUILT_IN}/{family}/");
        let custom = |value, commit| Value::Custom {
            value,
            commit,
            detail: None,
            link: None,
            paths: vec![],
        };
        let mut changes = Vec::new();
        let mut kept = BTreeSet::new();
        for (
            name,
            BuiltIn {
                value,
                commit,
                about,
            },
        ) in current
        {
            let key = format!("{prefix}{name}");
            if substate_protocol::keys::validate_key(&key).is_err() {
                continue;
            }
            let same = self.entries.get(&key).is_some_and(|entry| {
                matches!(&entry.value, Value::Custom { value: held, commit: at, .. }
                    if *held == value && *at == commit)
            });
            if !same {
                changes.push((key.clone(), custom(value, commit), about));
            }
            kept.insert(key);
        }
        for (key, entry) in self.entries.range(prefix.clone()..) {
            if !key.starts_with(&prefix) {
                break;
            }
            let cleared = matches!(&entry.value, Value::Custom { value, .. } if value.is_null());
            let ours = entry.source.kind == Writer::Service && entry.source.id == BUILT_IN_SOURCE;
            // A session's advice and notes stay with its key.
            let under = key
                .rsplit_once('/')
                .is_some_and(|(parent, _)| kept.contains(parent));
            if !kept.contains(key) && !under && !cleared && ours {
                changes.push((key.clone(), custom(Json::Null, None), None));
            }
        }
        if changes.is_empty() {
            return;
        }
        for (key, value, about) in changes {
            let source = ctx.source(Writer::Service, BUILT_IN_SOURCE);
            self.publish(&key, value, source, ctx);
            // A result about a branch and commit wakes the one session there.
            if let Some(owner) = about.and_then(|(branch, commit)| {
                crate::routing::owner(&branch, &commit, ctx.active).cloned()
            }) && let Some(entry) = self.entries.get_mut(&key)
            {
                entry.changed.insert(owner);
            }
        }
        self.evaluate(ctx);
    }

    /// The commit every input agrees on, if each holds the rule's value.
    fn holds(&self, rule: &Rule) -> Option<String> {
        let mut agreed: Option<&str> = None;
        for pattern in &rule.all {
            let mut any = false;
            for (key, entry) in &self.entries {
                if !watches(pattern, key) || self.rules.contains_key(key) {
                    continue;
                }
                let Value::Custom { value, commit, .. } = &entry.value else {
                    return None;
                };
                // A cleared key under a pattern is no longer one of its keys.
                if value.is_null() && is_pattern(pattern) {
                    continue;
                }
                let commit = commit.as_deref()?;
                if value != &rule.is || agreed.is_some_and(|other| other != commit) {
                    return None;
                }
                agreed = Some(commit);
                any = true;
            }
            if !any {
                return None;
            }
        }
        agreed.map(Into::into)
    }

    /// Bring each derived key in line with its inputs. A watcher is told
    /// only when the answer or its commit changes.
    fn evaluate(&mut self, ctx: &Context<'_>) {
        let rules: Vec<_> = self
            .rules
            .iter()
            .map(|(k, r)| (k.clone(), r.clone()))
            .collect();
        for (key, rule) in rules {
            let commit = self.holds(&rule);
            let answer = Json::Bool(commit.is_some());
            let current = self.entries.get(&key).is_some_and(|entry| {
                matches!(&entry.value, Value::Custom { value, commit: held, .. }
                    if *value == answer && *held == commit)
            });
            if !current {
                self.derive(&key, answer, commit, Some(rule.detail()), ctx);
            }
        }
    }

    fn derive(
        &mut self,
        key: &str,
        value: Json,
        commit: Option<String>,
        detail: Option<String>,
        ctx: &Context<'_>,
    ) {
        let value = Value::Custom {
            value,
            commit,
            detail,
            link: None,
            paths: vec![],
        };
        self.publish(key, value, ctx.source(Writer::Service, RULE_SOURCE), ctx);
    }

    fn publish(&mut self, key: &str, value: Value, source: Source, ctx: &Context<'_>) {
        let own = |id: &SessionId| source.kind == Writer::Session && source.id == id.0;
        let mut changed = BTreeSet::new();
        // Watchers hear the change. A key's paths are data and wake no one.
        for id in ctx.active.keys() {
            if !own(id)
                && self
                    .subscriptions
                    .get(id)
                    .is_some_and(|keys| keys.iter().any(|pattern| watches(pattern, key)))
            {
                changed.insert(id.clone());
            }
        }
        let old = self.entries.remove(key);
        let version = old.as_ref().map_or(1, |entry| entry.version + 1);
        self.position = ctx.position;
        self.entries.insert(
            key.into(),
            Entry {
                value,
                version,
                position: ctx.position,
                source,
                changed,
                introduced: BTreeMap::new(),
                noted: BTreeSet::new(),
                tells: None,
            },
        );
    }
}

#[cfg(test)]
mod tests;
