//! Shared keys for one authorised stream. The service supplies the time,
//! active sessions and next position under its stream lock.
pub mod rows;
pub mod sessions;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use substate_protocol::keys::{
    ADVICE, About, BUILT_IN_SOURCE, BuiltIn, Deploy, EXPIRY_SOURCE, Json, Kind, MAX_RULES,
    MESSAGES, Message, NOTES, Notice, Operation, RULE_SOURCE, Record, SESSIONS, Source, Writer,
    built_in_key, is_pattern, session_key, watches,
};
use substate_protocol::state::{Outcome, Rollout};
use substate_protocol::{SessionId, Told, WorkingSet};

/// How many things a session's advice or notes key keeps, newest last.
const TOLD: usize = 20;

/// How many of a session's landings are kept, newest last.
const LANDED: usize = 20;

/// Where CI reports each branch's landing.
pub const LANDINGS: &str = "land/";

/// How long how a landing went is kept unless its CI says, in seconds: its key names a branch.
const LANDED_FOR: u64 = 30 * 24 * 60 * 60;

/// The watch of every key, which hears every deploy.
const EVERYTHING: &str = "**";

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
    /// Integration sources, by the key or `PREFIX/` each one's grant names.
    /// Only that source sets the keys there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owners: BTreeMap<String, String>,
    subscriptions: BTreeMap<SessionId, BTreeSet<String>>,
    /// The names a session watches only until a change to one wakes it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    once: BTreeMap<SessionId, BTreeSet<String>>,
    /// The commits each session's work landed as, for deploys to be
    /// judged by.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    landed: BTreeMap<SessionId, Vec<String>>,
    position: u64,
}

/// One key a reflection writes: the key, what it holds now, and whom
/// it is about.
type Change = (String, Value, Option<About>);

/// What an integration source reports for one key its scope names.
#[derive(Clone, Debug, Default)]
pub struct Reported {
    pub value: Json,
    pub commit: Option<String>,
    /// The report's title.
    pub detail: Option<String>,
    pub link: Option<String>,
    pub about: Option<About>,
    pub expires_at: Option<u64>,
}

/// What [`Store::expire`] took: the keys it cleared, and those it dropped whole.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Expired {
    pub cleared: BTreeSet<String>,
    pub dropped: BTreeSet<String>,
}

fn custom(value: Json, commit: Option<String>) -> Value {
    Value::Custom {
        value,
        commit,
        detail: None,
        link: None,
    }
}

/// Whether any of these names or patterns watches the key.
fn named<'a>(names: impl IntoIterator<Item = &'a String>, key: &str) -> bool {
    names.into_iter().any(|name| watches(name, key))
}

/// Refused for a key an integration source sets.
const SOURCE_SETS: &str = "a source sets this key";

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
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    changed: BTreeSet<SessionId>,
    // A session that starts watching is told what the key already holds,
    // once, at the position where it began. One whose watch ended with a
    // change is owed that change until it has read as far as its position,
    // even if the key changes again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    introduced: BTreeMap<SessionId, u64>,
    // Sessions this change rides along with, at their next wake.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    noted: BTreeSet<SessionId>,
    // On a session's advice or notes key, the session it tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tells: Option<SessionId>,
    // On a session's messages key, the session the lines are for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    messages: Option<SessionId>,
    // When the key clears by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<u64>,
}

/// A key's value. Its one variant is the tag stores save it with.
#[derive(Clone, Serialize, Deserialize)]
enum Value {
    Custom {
        value: substate_protocol::keys::Json,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        detail: Option<String>,
        link: Option<String>,
    },
}

impl Value {
    /// For a deploy with its commit, whether it succeeded.
    fn deployed(&self) -> Option<bool> {
        let Self::Custom { value, commit, .. } = self;
        commit.as_ref()?;
        let rollout = Rollout::of(value)?;
        Some(rollout.status == Outcome::Deployed)
    }
}

impl Entry {
    fn deployed(&self) -> Option<bool> {
        self.value.deployed()
    }

    /// For the key of a branch that landed, the commit it landed as.
    fn landed(&self, key: &str) -> Option<String> {
        let Value::Custom { value, commit, .. } = &self.value;
        let (_, commit) = crate::github::landing(key, value, commit.as_ref()?)?;
        Some(commit)
    }

    fn under_way(&self, key: &str) -> bool {
        let Value::Custom { value, .. } = &self.value;
        crate::github::landing_under_way(key, value)
    }

    fn cleared(&self) -> bool {
        matches!(&self.value, Value::Custom { value, .. } if value.is_null())
    }

    fn status(&self) -> String {
        if self.messages.is_some() {
            return "message".into();
        }
        if self.tells.is_some() {
            return Told::status(&self.told());
        }
        let Value::Custom { value, .. } = &self.value;
        substate_protocol::keys::label(Some(value))
    }

    fn record(&self, key: &str) -> Record {
        let Value::Custom {
            value,
            commit,
            detail,
            link,
        } = &self.value;
        Record {
            value: (!value.is_null()).then(|| value.clone()),
            key: key.into(),
            status: self.status(),
            commit: commit.clone(),
            detail: detail.clone(),
            link: link.clone(),
            version: self.version,
            position: self.position,
            source: self.source.clone(),
            expires_at: self.expires_at,
        }
    }

    fn notice(&self, key: &str, id: &SessionId, after: u64) -> Option<Notice> {
        let introduced = self.introduced.get(id).filter(|&&at| at > after);
        if self.position <= after && introduced.is_none() {
            return None;
        }
        let fresh = self.position > after;
        let changed = fresh && self.changed.contains(id);
        // One owed an older change hears a change, not what the key held.
        let standing = !changed && introduced.is_some_and(|&at| at > self.position);
        let (position, kind) = if changed {
            (self.position, Kind::Changed)
        } else if fresh && self.noted.contains(id) {
            (self.position, Kind::Noted)
        } else {
            let at = *introduced?;
            // Only a deploy is introduced as a note.
            let held = self.noted.contains(id) && self.deployed().is_some();
            (at, if held { Kind::Noted } else { Kind::Changed })
        };
        let told = if self.tells.as_ref() == Some(id) {
            coalesce(self.told(), after)
        } else {
            Vec::new()
        };
        let messages = match &self.value {
            Value::Custom { value, .. } if self.messages.as_ref() == Some(id) => {
                Message::list(value)
                    .into_iter()
                    .filter(|message| message.position > after)
                    .collect()
            }
            _ => Vec::new(),
        };
        let Value::Custom {
            commit,
            detail,
            link,
            ..
        } = &self.value;
        // Others' words stay in the key, to be read as theirs.
        let ours = self.source.kind == Writer::Service;
        Some(Notice {
            position,
            key: key.into(),
            status: self.status(),
            kind,
            commit: commit.clone(),
            told,
            messages,
            deploy: None,
            standing,
            no_deploy: false,
            detail: detail.clone().filter(|_| ours),
            link: link.clone().filter(|_| ours),
        })
    }

    /// What an advice or notes key holds, oldest first.
    fn told(&self) -> Vec<Told> {
        let Value::Custom { value, .. } = &self.value;
        Told::list(value)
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

    /// Whether a rule reads the key, or a watch of a session that isn't
    /// `gone` names it. A pattern asks for whatever is there, so it keeps
    /// no key in use.
    pub fn uses(&self, key: &str, gone: &BTreeSet<SessionId>) -> bool {
        let read = |rule: &Rule| rule.all.iter().any(|name| watches(name, key));
        self.rules.values().any(read)
            || self
                .subscriptions
                .iter()
                .any(|(id, names)| !gone.contains(id) && names.contains(key))
    }

    /// Drop the keys cleared at `until` or before that expired, or that only
    /// Substate or an integration sets, with what sessions had still to hear
    /// of them. Any other key people set stays: a conditional set names its version, which must not
    /// come around again.
    pub fn forget(&mut self, until: u64) {
        use substate_protocol::keys::{built_in, role_definition};
        let owners = &self.owners;
        self.entries.retain(|key, entry| {
            let ours = built_in(key) && role_definition(key).is_none();
            let owned = owners.keys().any(|scope| watches(scope, key));
            let expired = entry.source.kind == Writer::Service && entry.source.id == EXPIRY_SOURCE;
            !entry.cleared() || entry.source.at > until || !(ours || owned || expired)
        });
    }

    /// When the next key expires.
    pub fn next_expiry(&self) -> Option<u64> {
        self.entries.values().filter_map(|e| e.expires_at).min()
    }

    /// Give each finished landing its end, counted from when it finished.
    /// Call it before saving what an operation changed.
    pub fn date_landings(&mut self) {
        let landings = self.entries.range_mut(LANDINGS.to_owned()..);
        for (key, entry) in landings.take_while(|(key, _)| key.starts_with(LANDINGS)) {
            if entry.expires_at.is_none() && !entry.cleared() && !entry.under_way(key) {
                entry.expires_at = Some(entry.source.at + LANDED_FOR);
            }
        }
    }

    /// Clear the keys whose time is up and tell whoever watches them. How a
    /// landing went is dropped whole, telling no one: it is long over, and
    /// even a cleared key would keep its branch's name.
    pub fn expire(&mut self, ctx: &Context<'_>) -> Expired {
        let due = self.entries.iter().filter(|(_, entry)| {
            let at = entry.expires_at;
            at.is_some_and(|at| at <= ctx.now)
        });
        let (dropped, cleared): (BTreeSet<_>, BTreeSet<_>) = due
            .map(|(key, entry)| (key.clone(), entry.under_way(key)))
            .partition(|(key, under_way)| key.starts_with(LANDINGS) && !under_way);
        let names = |keys: BTreeSet<(String, bool)>| keys.into_iter().map(|(key, _)| key).collect();
        let expired = Expired {
            cleared: names(cleared),
            dropped: names(dropped),
        };
        if !expired.dropped.is_empty() {
            self.entries.retain(|key, _| !expired.dropped.contains(key));
            self.position = ctx.position;
            self.evaluate(ctx);
        }
        let clears = expired.cleared.iter();
        let clears = clears.map(|key| (key.clone(), custom(Json::Null, None), None));
        let source = ctx.source(Writer::Service, EXPIRY_SOURCE);
        self.write_reflection(clears.collect(), &source, ctx);
        expired
    }

    /// What each session watches.
    pub fn into_subscriptions(self) -> BTreeMap<SessionId, BTreeSet<String>> {
        self.subscriptions
    }

    pub fn notices(&self, id: &SessionId, after: u64) -> Vec<Notice> {
        let mut pending: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| {
                let mut notice = entry.notice(key, id, after)?;
                notice.deploy = entry
                    .deployed()
                    .filter(|_| self.judges_deploys(id, || self.has_files(id)))
                    .map(|live| Deploy {
                        live,
                        landed: self.landed.get(id).cloned().unwrap_or_default(),
                    });
                notice.no_deploy = self.lands_unwatched(id, key, entry);
                Some(notice)
            })
            .collect();
        pending.sort_by_key(|notice| notice.position);
        pending
    }

    /// Whether the key says work the session landed is in, deploys are
    /// reported here, and it watches none of them.
    fn lands_unwatched(&self, id: &SessionId, key: &str, entry: &Entry) -> bool {
        let Some(commit) = entry.landed(key) else {
            return false;
        };
        if !self.landed.get(id).is_some_and(|own| own.contains(&commit)) {
            return false;
        }
        let watched = |key: &str| {
            let names = self.subscriptions.get(id);
            names.is_some_and(|names| names.iter().any(|name| watches(name, key)))
        };
        let mut deploys = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.deployed().is_some())
            .peekable();
        deploys.peek().is_some() && !deploys.any(|(key, _)| watched(key))
    }

    /// Whether a deploy wakes this session only when it carries work the
    /// session landed. It has work of its own, landings are reported here,
    /// so its own would be known, and it didn't ask for every key.
    fn judges_deploys(&self, id: &SessionId, has_files: impl FnOnce() -> bool) -> bool {
        let everything = self
            .subscriptions
            .get(id)
            .is_some_and(|keys| keys.contains(EVERYTHING));
        let reported = || self.landings().any(|(_, entry)| !entry.cleared());
        !everything && (self.landed.contains_key(id) || (reported() && has_files()))
    }

    /// The deploys that are older than the work the session wants live, and
    /// so ride along with its next wake: those reported before its newest
    /// landing, and all of them while it awaits its next. One reported since
    /// isn't held for lacking the landing: CI may deploy a service only when
    /// a landing changes it, so none might ever carry it.
    fn old_deploys(&self, id: &SessionId, work: &WorkingSet) -> BTreeSet<String> {
        if !self.judges_deploys(id, || !work.files.is_empty()) {
            return BTreeSet::new();
        }
        let newest = self.landed.get(id).and_then(|landed| landed.last());
        let landed_at = self
            .landings()
            .filter(|(_, entry)| {
                let Value::Custom { commit, .. } = &entry.value;
                commit.is_some() && commit.as_ref() == newest
            })
            .map(|(_, entry)| entry.position)
            .max();
        let awaits = self.awaits_landing(id, work);
        self.entries
            .iter()
            .filter(|(_, entry)| {
                entry.deployed().is_some()
                    && (awaits || landed_at.is_some_and(|at| entry.position < at))
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Whether the session watches the landing of the branch it is on, still
    /// to come. Another branch's says nothing of when its own work is out.
    fn awaits_landing(&self, id: &SessionId, work: &WorkingSet) -> bool {
        let (Some(branch), Some(watched)) = (&work.branch, self.subscriptions.get(id)) else {
            return false;
        };
        watched.iter().any(|key| {
            let own = key
                .strip_prefix(LANDINGS)
                .is_some_and(|b| crate::github::same_branch(branch, b));
            let entry = self.entries.get(key);
            own && entry.and_then(|entry| entry.landed(key)).is_none()
        })
    }

    fn landings(&self) -> impl Iterator<Item = (&String, &Entry)> {
        self.entries
            .range(LANDINGS.to_owned()..)
            .take_while(|(key, _)| key.starts_with(LANDINGS))
    }

    /// Whether the session's own key lists files it changed.
    fn has_files(&self, id: &SessionId) -> bool {
        let family = built_in_key(SESSIONS, "");
        self.entries
            .range(family.clone()..)
            .take_while(|(key, _)| key.starts_with(&family))
            .any(|(_, entry)| {
                let Value::Custom { value, .. } = &entry.value;
                value["id"].as_str() == Some(&id.0)
                    && value["files"].as_array().is_some_and(|f| !f.is_empty())
            })
    }

    /// Remember a landing for the sessions whose work it is: those on the
    /// branch, and those that watch its key by name, as a session that has
    /// moved on to its next branch does.
    fn record_landing(&mut self, key: &str, value: &Value, ctx: &Context<'_>) {
        let Value::Custom {
            value,
            commit: Some(commit),
            ..
        } = value
        else {
            return;
        };
        let Some((branch, commit)) = crate::github::landing(key, value, commit) else {
            return;
        };
        for (id, work) in ctx.active {
            let on = work
                .branch
                .as_deref()
                .is_some_and(|b| crate::github::same_branch(b, &branch));
            let named = self
                .subscriptions
                .get(id)
                .is_some_and(|keys| keys.contains(key));
            if !on && !named {
                continue;
            }
            let landed = self.landed.entry(id.clone()).or_default();
            if !landed.contains(&commit) {
                landed.push(commit.clone());
                let extra = landed.len().saturating_sub(LANDED);
                landed.drain(..extra);
            }
        }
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
            .map(|entry| entry.record(key))
            .into_iter()
            .collect()
    }

    /// Every key's record, cleared ones included.
    pub fn statuses(&self) -> impl Iterator<Item = Record> {
        self.entries.iter().map(|(k, e)| e.record(k))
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
                self.once.remove(actor);
                self.landed.remove(actor);
                for entry in self.entries.values_mut() {
                    entry.changed.remove(actor);
                    entry.introduced.remove(actor);
                    entry.noted.remove(actor);
                }
                self.position = ctx.position;
                Ok(Vec::new())
            }
            _ if !ctx.active.contains_key(actor) => Err("inactive session"),
            // A watch adds to what the session watches. A name stays until
            // the session has heard a change under it, or unwatches or ends.
            Operation::Subscribe {
                keys,
                heard,
                read,
                once,
            } => {
                let finished = self.finish(actor, &keys, &heard);
                if keys.is_empty() {
                    if finished {
                        self.position = ctx.position;
                    }
                    return Ok(Vec::new());
                }
                let marked = self.once.entry(actor.clone()).or_default();
                for key in &keys {
                    if once {
                        marked.insert(key.clone());
                    } else {
                        marked.remove(key);
                    }
                }
                if marked.is_empty() {
                    self.once.remove(actor);
                }
                let watched = self.subscriptions.entry(actor.clone()).or_default();
                let added: Vec<String> = keys
                    .into_iter()
                    .filter(|key| watched.insert(key.clone()))
                    .collect();
                let old = self.old_deploys(actor, &ctx.active[actor]);
                for pattern in &added {
                    for (key, entry) in &mut self.entries {
                        let own =
                            entry.source.kind == Writer::Session && entry.source.id == actor.0;
                        // One owed an older change may have read that one.
                        let introduced = entry.introduced.get(actor);
                        let told = entry.changed.contains(actor)
                            || introduced.is_some_and(|&at| at >= entry.position)
                            || read.get(key) == Some(&entry.version);
                        let tells = !entry.cleared() && !entry.under_way(key);
                        if watches(pattern, key) && !own && !told && tells {
                            entry.introduced.insert(actor.clone(), ctx.position);
                            if old.contains(key) {
                                entry.noted.insert(actor.clone());
                            }
                        }
                    }
                }
                self.position = ctx.position;
                Ok(Vec::new())
            }
            Operation::Unsubscribe { keys } => Ok(self.unsubscribe(actor, keys, ctx)),
            Operation::Set { ref key, .. } if self.rules.contains_key(key) => {
                Err("a rule sets this key")
            }
            Operation::Set { .. } => self.set(ctx.source(Writer::Session, &actor.0), op, ctx),
            Operation::Tell { to, text } => self.message(actor, &to, text, ctx),
            Operation::Rule { ref key, .. } if self.owned(key) => Err(SOURCE_SETS),
            Operation::Rule { key, all, is } => self.rule(key, all, is, ctx),
        }
    }

    /// End the watches that told the session of the keys it `heard`, but for
    /// the names it watches again. A change since is still told, though the
    /// key may change again. Returns whether any watch ended.
    fn finish(&mut self, actor: &SessionId, again: &[String], heard: &[String]) -> bool {
        let Some(watched) = self.subscriptions.get_mut(actor) else {
            return false;
        };
        let (kept, ended): (BTreeSet<_>, BTreeSet<_>) = std::mem::take(watched)
            .into_iter()
            .partition(|name| again.contains(name) || !heard.iter().any(|key| watches(name, key)));
        *watched = kept;
        if let Some(marked) = self.once.get_mut(actor) {
            marked.retain(|name| watched.contains(name));
        }
        if watched.is_empty() {
            self.subscriptions.remove(actor);
        }
        for (key, entry) in &mut self.entries {
            if entry.changed.contains(actor) && named(&ended, key) {
                entry.introduced.insert(actor.clone(), entry.position);
            }
        }
        !ended.is_empty()
    }

    /// Drops exactly the names given, and what a dropped watch had still to
    /// introduce. Answers with a record for each name it didn't watch.
    fn unsubscribe(
        &mut self,
        actor: &SessionId,
        keys: Vec<String>,
        ctx: &Context<'_>,
    ) -> Vec<Record> {
        let watched = self.subscriptions.entry(actor.clone()).or_default();
        let (dropped, unknown): (Vec<_>, Vec<_>) =
            keys.into_iter().partition(|key| watched.remove(key));
        let left = watched.clone();
        if left.is_empty() {
            self.subscriptions.remove(actor);
        }
        if let Some(marked) = self.once.get_mut(actor) {
            for key in &dropped {
                marked.remove(key);
            }
            if marked.is_empty() {
                self.once.remove(actor);
            }
        }
        for (key, entry) in &mut self.entries {
            if named(&dropped, key) && !named(&left, key) {
                entry.introduced.remove(actor);
            }
        }
        self.position = ctx.position;
        let source = ctx.source(Writer::Service, BUILT_IN_SOURCE);
        unknown
            .into_iter()
            .map(|key| Record {
                value: None,
                key,
                status: substate_protocol::keys::NOT_WATCHED.into(),
                commit: None,
                detail: None,
                link: None,
                version: 0,
                position: ctx.position,
                source: source.clone(),
                expires_at: None,
            })
            .collect()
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
            if_version,
            expires_in,
        } = op
        else {
            return Err("expected set");
        };
        if self.owned(&key) {
            return Err(SOURCE_SETS);
        }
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
            },
            source,
            ctx,
        );
        let entry = self.entries.get_mut(&key).expect("just published");
        entry.expires_at = expires_in.map(|seconds| ctx.now + seconds);
        let record = entry.record(&key);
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
            for (part, entries) in [(ADVICE, advice), (NOTES, notes)] {
                if entries.is_empty() {
                    continue;
                }
                let key = session_key(name, part);
                let mut list = self.entries.get(&key).map(Entry::told).unwrap_or_default();
                list.extend(entries);
                let list = list.split_off(list.len().saturating_sub(TOLD));
                let value = Value::Custom {
                    value: Told::value(&list),
                    commit: None,
                    detail: None,
                    link: None,
                };
                self.publish(
                    &key,
                    value,
                    ctx.source(Writer::Service, BUILT_IN_SOURCE),
                    ctx,
                );
                let entry = self.entries.get_mut(&key).expect("just published");
                entry.tells = Some(id.clone());
                if part == ADVICE {
                    entry.changed.insert(id.clone());
                } else {
                    entry.noted.insert(id.clone());
                }
            }
        }
    }

    /// Keep a line one session tells another in the recipient's
    /// `substate/sessions/NAME/messages`, which wakes it once. It keeps the
    /// latest few.
    fn message(
        &mut self,
        from: &SessionId,
        to: &str,
        text: String,
        ctx: &Context<'_>,
    ) -> Result<Vec<Record>, &'static str> {
        let names = sessions::names(ctx.active);
        let sender = names.get(from).ok_or("inactive session")?.clone();
        let recipient = names
            .iter()
            .find(|(_, name)| name.as_str() == to)
            .map(|(id, _)| (*id).clone())
            .ok_or("no active session has that name")?;
        if recipient == *from {
            return Err("a session cannot tell itself");
        }
        let key = session_key(to, MESSAGES);
        let mut list: Vec<Message> = match self.entries.get(&key).map(|entry| &entry.value) {
            Some(Value::Custom { value, .. }) => Message::list(value),
            _ => Vec::new(),
        };
        list.push(Message {
            position: ctx.position,
            from: sender,
            branch: ctx.active.get(from).and_then(|work| work.branch.clone()),
            text,
        });
        let list = list.split_off(list.len().saturating_sub(TOLD));
        let value = Value::Custom {
            value: Message::value(&list),
            commit: None,
            detail: None,
            link: None,
        };
        // Substate keeps the line, so it is cleared with the recipient's key;
        // the line names its sender.
        self.publish(
            &key,
            value,
            ctx.source(Writer::Service, BUILT_IN_SOURCE),
            ctx,
        );
        let entry = self.entries.get_mut(&key).expect("just published");
        entry.messages = Some(recipient.clone());
        entry.changed.insert(recipient);
        Ok(vec![entry.record(&key)])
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

    /// Clear every key under `pattern` that people or sources set, as someone
    /// who tidies the store does, and wake whoever watches one. Substate's own
    /// keys and a rule's stay: they say what is so. A source sets its key again
    /// when it next reports it. Returns the names cleared.
    pub fn delete(
        &mut self,
        actor: &SessionId,
        pattern: &str,
        ctx: &Context<'_>,
    ) -> BTreeSet<String> {
        use substate_protocol::{dashboard::PROPOSAL_KEY, keys::built_in};
        let changes: Vec<Change> = self
            .held_under(pattern, &BTreeSet::new())
            .into_iter()
            .filter(|(key, ..)| {
                !built_in(key) && !self.rules.contains_key(key) && key != PROPOSAL_KEY
            })
            .collect();
        let names = changes.iter().map(|(key, ..)| key.clone()).collect();
        self.write_reflection(changes, &ctx.source(Writer::Session, &actor.0), ctx);
        names
    }

    /// Whether an integration source's scope names `key`.
    fn owned(&self, key: &str) -> bool {
        self.owners.keys().any(|scope| watches(scope, key))
    }

    /// Make the keys `source`'s grant names hold exactly `current`, and only
    /// that source set them. Keys there it doesn't report are cleared,
    /// whoever set them, and rules there stop: the source takes them. With
    /// no scopes, a source that is gone gives up its keys, cleared.
    /// Returns each landing it newly reports, as branch and commit.
    pub fn reflect_source(
        &mut self,
        source: &str,
        scopes: &[String],
        current: BTreeMap<String, Reported>,
        ctx: &Context<'_>,
    ) -> Vec<(String, String)> {
        let writer = ctx.source(Writer::Source, source);
        let gone: Vec<String> = self
            .owners
            .iter()
            .filter(|(held, owner)| *owner == source && !scopes.contains(held))
            .map(|(held, _)| held.clone())
            .collect();
        let mut changes = Vec::new();
        for held in gone {
            self.owners.remove(&held);
            changes.extend(self.held_under(&held, &BTreeSet::new()));
            self.position = ctx.position;
        }
        for scope in scopes {
            // Owning a scope is itself a change, so it is saved even before
            // the source reports anything.
            if self
                .owners
                .insert(scope.clone(), source.to_owned())
                .as_deref()
                != Some(source)
            {
                self.position = ctx.position;
            }
            self.rules.retain(|key, _| !watches(scope, key));
        }
        let mut kept = BTreeSet::new();
        let mut landings = Vec::new();
        let mut expiries = Vec::new();
        for (key, report) in current {
            if !scopes.iter().any(|scope| watches(scope, &key))
                || substate_protocol::keys::validate_key(&key).is_err()
            {
                continue;
            }
            let same = self.entries.get(&key).is_some_and(|entry| {
                entry.source.kind == Writer::Source
                    && entry.source.id == source
                    && matches!(&entry.value, Value::Custom { value, commit, detail, link }
                        if *value == report.value && *commit == report.commit
                            && *detail == report.detail && *link == report.link)
            });
            if !same {
                if let Some(landing) = report
                    .commit
                    .as_deref()
                    .and_then(|commit| crate::github::landing(&key, &report.value, commit))
                {
                    landings.push(landing);
                }
                expiries.push((key.clone(), report.expires_at));
                let value = Value::Custom {
                    value: report.value,
                    commit: report.commit,
                    detail: report.detail,
                    link: report.link,
                };
                changes.push((key.clone(), value, report.about));
            } else if let Some(entry) = self.entries.get_mut(&key) {
                // The same again, for longer or for good, is no news. A
                // landing's end may be the one Substate gave it.
                let dated = report.expires_at.is_none() && key.starts_with(LANDINGS);
                if entry.expires_at != report.expires_at && !dated {
                    entry.expires_at = report.expires_at;
                    self.position = ctx.position;
                }
            }
            kept.insert(key);
        }
        for scope in scopes {
            changes.extend(self.held_under(scope, &kept));
        }
        self.write_reflection(changes, &writer, ctx);
        for (key, expires_at) in expiries {
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.expires_at = expires_at;
            }
        }
        landings
    }

    /// Clears for every key under `scope` that holds a value and isn't kept.
    fn held_under(&self, scope: &str, kept: &BTreeSet<String>) -> Vec<Change> {
        self.entries
            .iter()
            .filter(|(key, entry)| {
                watches(scope, key)
                    && !kept.contains(*key)
                    && !matches!(&entry.value, Value::Custom { value, .. } if value.is_null())
            })
            .map(|(key, _)| (key.clone(), custom(Json::Null, None), None))
            .collect()
    }

    fn write_reflection(&mut self, changes: Vec<Change>, source: &Source, ctx: &Context<'_>) {
        if changes.is_empty() {
            return;
        }
        for (key, value, about) in changes {
            self.publish(&key, value, source.clone(), ctx);
            // It wakes the one session it is about, or waits for its next wake.
            if let Some(about) = &about
                && let Some(owner) = crate::routing::reached(about, ctx.active).cloned()
                && let Some(entry) = self.entries.get_mut(&key)
            {
                if matches!(about, About::Note(_)) {
                    entry.noted.insert(owner);
                } else {
                    entry.changed.insert(owner);
                }
            }
        }
        self.evaluate(ctx);
    }

    /// Say who is working, on what and where they meet, from the sessions
    /// active now. A session that ends has its key cleared.
    pub fn reflect_sessions(&mut self, ctx: &Context<'_>) {
        self.reflect(SESSIONS, sessions::project(ctx.active), ctx);
    }

    /// Make the keys under `substate/FAMILY/` say exactly `current`: set the
    /// ones that differ and clear the ones Substate wrote that are no longer
    /// there. A role's definition, which people set, stays. Watchers hear
    /// only what changed. Names that cannot be key words are left out.
    pub fn reflect(&mut self, family: &str, current: BTreeMap<String, BuiltIn>, ctx: &Context<'_>) {
        let prefix = built_in_key(family, "");
        let mut changes = Vec::new();
        let mut kept = BTreeSet::new();
        for (
            name,
            BuiltIn {
                value,
                commit,
                detail,
                link,
                about,
            },
        ) in current
        {
            let key = format!("{prefix}{name}");
            if substate_protocol::keys::validate_key(&key).is_err() {
                continue;
            }
            let same = self.entries.get(&key).is_some_and(|entry| {
                matches!(&entry.value, Value::Custom { value: held, commit: at, link: to, .. }
                    if *held == value && *at == commit && *to == link)
            });
            if !same {
                let value = Value::Custom {
                    value,
                    commit,
                    detail,
                    link,
                };
                changes.push((key.clone(), value, about));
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
        let source = ctx.source(Writer::Service, BUILT_IN_SOURCE);
        self.write_reflection(changes, &source, ctx);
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
                let Value::Custom { value, commit, .. } = &entry.value;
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
        };
        self.publish(key, value, ctx.source(Writer::Service, RULE_SOURCE), ctx);
    }

    fn publish(&mut self, key: &str, value: Value, source: Source, ctx: &Context<'_>) {
        let own = |id: &SessionId| source.kind == Writer::Session && source.id == id.0;
        let (mut changed, mut noted) = (BTreeSet::new(), BTreeSet::new());
        self.record_landing(key, &value, ctx);
        // The client may hold a deploy it judges, so that deploy can't end
        // a watch kept only until one wakes the session.
        let deploy = value.deployed().is_some();
        let judging: BTreeMap<SessionId, bool> = ctx
            .active
            .iter()
            .filter(|(id, work)| deploy && self.judges_deploys(id, || !work.files.is_empty()))
            .map(|(id, work)| (id.clone(), self.awaits_landing(id, work)))
            .collect();
        let Value::Custom { value: held, .. } = &value;
        let under_way = crate::github::landing_under_way(key, held);
        let old = self.entries.remove(key);
        // Whoever stopped watching with an older change may not have read
        // that yet. Those who still watch are told of this one below.
        let mut introduced = old
            .as_ref()
            .map_or_else(BTreeMap::new, |e| e.introduced.clone());
        introduced.retain(|id, _| {
            let watched = self.subscriptions.get(id);
            let watching = watched.is_some_and(|names| named(names, key));
            ctx.active.contains_key(id) && !own(id) && !watching
        });
        // Watchers hear the change, and stop watching the names they
        // watched only until one woke them. They wait for a landing's end.
        for id in ctx.active.keys().filter(|_| !under_way) {
            let Some(watched) = self.subscriptions.get_mut(id) else {
                continue;
            };
            if own(id) || !named(&*watched, key) {
                continue;
            }
            let judged = judging.get(id);
            if judged == Some(&true) {
                noted.insert(id.clone());
            } else {
                changed.insert(id.clone());
            }
            if judged.is_some() {
                continue;
            }
            if let Some(marked) = self.once.get_mut(id) {
                marked.retain(|pattern| {
                    let done = watches(pattern, key);
                    if done {
                        watched.remove(pattern);
                    }
                    !done
                });
                if !named(&*watched, key) {
                    introduced.insert(id.clone(), ctx.position);
                }
                if marked.is_empty() {
                    self.once.remove(id);
                }
            }
        }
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
                introduced,
                noted,
                tells: None,
                messages: None,
                expires_at: None,
            },
        );
    }
}

#[cfg(test)]
mod tests;
