//! Advisory overlap decisions for one authorised scope. The service supplies
//! validated snapshots in stream order, decides liveness and delivers signals.
pub mod github;
pub mod groups;
pub mod keys;
pub mod memory;
mod order;
mod ranges;
pub mod routing;
pub mod saved;
mod tally;

pub use memory::Memory;

use ranges::Ranges;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use substate_protocol::{Advice, BuildOn, Lines, ReportId, SessionId, Signal, WorkingSet};
pub use tally::Tally;

/// Tracks only active work. Use one instance per repository and audience.
/// Advice never prevents a session from changing its reported lines.
#[derive(Clone, Default)]
pub struct Coordinator {
    sessions: BTreeMap<SessionId, Files>,
    // Names the leader in yield advice. Sessions that report none stay unnamed.
    names: BTreeMap<SessionId, String>,
    // Each session's branch, which advice names before the session.
    branches: BTreeMap<SessionId, String>,
    // Commits each session's branch held once and no longer does, as
    // after a rebase: a branch still holding them was built on the old one.
    former: BTreeMap<SessionId, Arc<BTreeSet<String>>>,
    // The sessions each recipient was last told to wait for, by path.
    held: Held,
    // Each session's newest commit beyond its base: a branch holding it is
    // built on that session's.
    heads: BTreeMap<SessionId, String>,
    generated: BTreeSet<String>,
    tally: Tally,
}

type Files = BTreeMap<String, File>;
type Held = BTreeMap<(SessionId, String), BTreeSet<SessionId>>;

/// A session's place in line on a path, for the lines it had then.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Queued {
    at: u64,
    /// The base those lines are on. A rebase moves the place to the lines
    /// the session has just after it, as lines rebased cannot be told apart.
    base: Arc<str>,
    /// Lines reported since are newer than the place.
    lines_until: u64,
}

/// How many dropped commits a session's branch remembers.
const MAX_FORMER: usize = 4 * substate_protocol::MAX_COMMITS;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    origin: Option<String>,
    picked: bool,
    coverage: Coverage,
    /// Since when the session has changed the path, without a break.
    since: u64,
    /// Since when the session's branch has been pushed as it stands.
    pushed: Option<u64>,
    /// Since when the session has waited its turn here. Among sessions yet
    /// to push it keeps that place while it rebases, until its work leaves
    /// the path; a pushed branch still goes ahead of it.
    queued: Option<Queued>,
    /// The session's commits beyond its base. Saved once for the session,
    /// as is what it dropped.
    #[serde(skip)]
    stack: Arc<BTreeSet<String>>,
    /// Commits the session's branch has held and since dropped.
    #[serde(skip)]
    former: Arc<BTreeSet<String>>,
    /// The checkout the session works in.
    #[serde(skip)]
    checkout: Option<Arc<str>>,
}

/// How two sessions' changes to one path meet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Encounter {
    /// Apart, or neither in line yet: each carries on.
    Note,
    /// Ordered line by line.
    Lines,
    /// Ordered as one stretch, as their lines can't be compared.
    Whole,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum Coverage {
    Generated,
    Unknown,
    Known {
        base: Arc<str>,
        ranges: Ranges,
        /// The same ranges on the comparison branch's newer contents.
        rebased: Option<(Arc<str>, Ranges)>,
    },
}

impl File {
    // Only positive evidence can rule out a pair. Two dirty paths both
    // lack an origin and still need to be compared. A branch holding the
    // commit that last changed the path on the other is built on it there.
    /// Built on an earlier version of the peer's branch: this one holds a
    /// commit the peer has since dropped, so it must rebase onto it.
    fn stale(&self, peer: &Self) -> bool {
        !self.same_checkout(peer) && !self.stack.is_disjoint(&peer.former)
    }

    /// Both sessions report the same edits, one a moment after the other.
    fn same_checkout(&self, peer: &Self) -> bool {
        self.checkout.is_some() && self.checkout == peer.checkout
    }

    /// Pushed, or waiting its turn: either gives a place in line.
    fn placed(&self) -> bool {
        self.pushed.is_some() || self.queued.is_some()
    }

    fn shared(&self, peer: &Self) -> bool {
        let holds = |file: &Self, origin: &Option<String>| {
            origin
                .as_ref()
                .is_some_and(|commit| file.stack.contains(commit))
        };
        self.same_checkout(peer)
            || self.origin.is_some() && self.origin == peer.origin
            || holds(self, &peer.origin)
            || holds(peer, &self.origin)
    }

    /// The ranges on each base they are known for, the reported one first.
    /// When the session began on the path as it reports it now: its
    /// oldest line, as a line's age restarts on a new base.
    fn began(&self) -> u64 {
        self.views()
            .filter_map(|(_, ranges)| ranges.oldest())
            .min()
            .unwrap_or(self.since)
    }

    fn views(&self) -> impl Iterator<Item = (&str, &Ranges)> {
        let known = match &self.coverage {
            Coverage::Known {
                base,
                ranges,
                rebased,
            } => Some((
                (base.as_ref(), ranges),
                rebased
                    .as_ref()
                    .map(|(base, ranges)| (base.as_ref(), ranges)),
            )),
            _ => None,
        };
        known
            .into_iter()
            .flat_map(|(reported, rebased)| std::iter::once(reported).chain(rebased))
    }

    fn ranges(&self, comparison: &str) -> Option<&Ranges> {
        self.views()
            .find_map(|(base, ranges)| (base == comparison).then_some(ranges))
    }

    /// The base two files compare on, preferring this one's reported base.
    fn meet<'a>(&'a self, peer: &'a Self) -> Option<(&'a str, &'a Ranges, &'a Ranges)> {
        self.views()
            .find_map(|(base, ranges)| Some((base, ranges, peer.ranges(base)?)))
    }

    fn comparable<'a>(&'a self, peer: &'a Self) -> Option<(&'a Ranges, &'a Ranges)> {
        self.meet(peer).map(|(_, ranges, other)| (ranges, other))
    }

    /// How two sessions' changes to a path meet. Shared lines, and a whole
    /// file whose lines can't be compared, are ordered once one side has a
    /// place in line. Until then, both carry on and the first to push goes
    /// first.
    fn encounter(&self, peer: &Self) -> Encounter {
        if matches!(self.coverage, Coverage::Generated)
            || matches!(peer.coverage, Coverage::Generated)
        {
            return Encounter::Note;
        }
        let ordered = self.placed() || peer.placed();
        match self.comparable(peer) {
            Some((ranges, other)) if ordered && ranges.overlaps(other) => Encounter::Lines,
            None if ordered => Encounter::Whole,
            _ => Encounter::Note,
        }
    }
}

fn is_lockfile(path: &str) -> bool {
    matches!(
        path.rsplit('/').next().unwrap(),
        "Cargo.lock"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "bun.lock"
            | "bun.lockb"
            | "poetry.lock"
            | "uv.lock"
            | "Pipfile.lock"
            | "Gemfile.lock"
            | "composer.lock"
    )
}

impl Coordinator {
    /// Add exact repository-relative paths to the common lockfile defaults.
    pub fn with_generated_paths(paths: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            generated: paths.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// Add the commits a session's branch held and no longer does.
    fn dropped(&mut self, session: &SessionId, stack: &BTreeSet<String>) -> Arc<BTreeSet<String>> {
        let held = self
            .sessions
            .get(session)
            .and_then(|files| files.values().next())
            .map(|file| file.stack.clone());
        let former = self.former.entry(session.clone()).or_default();
        if let Some(held) = held
            && !held.is_subset(stack)
        {
            let next = Arc::make_mut(former);
            next.extend(held.difference(stack).cloned());
            // Older entries are as likely as newer ones to be held still,
            // so bound the set without any particular order.
            while next.len() > MAX_FORMER {
                next.pop_first();
            }
        }
        former.clone()
    }

    /// Session names and branches, as advice names others.
    fn labels(&self) -> Labels<'_> {
        (&self.names, &self.branches)
    }

    /// Replace a session's entire working set. An empty set clears its work.
    pub fn apply(
        &mut self,
        session: &SessionId,
        position: u64,
        mut work: WorkingSet,
    ) -> Vec<(SessionId, Signal)> {
        match work.session_name.as_deref() {
            Some(name) => self
                .names
                .insert(session.clone(), keys::sessions::word(name)),
            None => self.names.remove(session),
        };
        match work.branch.take() {
            Some(branch) => self.branches.insert(session.clone(), branch),
            None => self.branches.remove(session),
        };
        match work.commits.first() {
            Some(head) => self.heads.insert(session.clone(), head.clone()),
            None => self.heads.remove(session),
        };
        let stack: Arc<BTreeSet<String>> =
            Arc::new(std::mem::take(&mut work.commits).into_iter().collect());
        let base: Arc<str> = work.base.into();
        let checkout: Option<Arc<str>> = work.checkout.map(Arc::from);
        let former = self.dropped(session, &stack);
        let previous = self.sessions.get(session);
        let mut next = Files::new();
        for (path, lines) in work.files {
            let was = previous.and_then(|files| files.get(&path));
            let coverage = if self.generated.contains(&path) || is_lockfile(&path) {
                Coverage::Generated
            } else if let Some(lines) = lines {
                // The commit that last changed the path names its base
                // contents more precisely than the merge-base does.
                let base = work
                    .bases
                    .remove(&path)
                    .map_or_else(|| base.clone(), Arc::from);
                // A rebase onto the branch's newer contents keeps the ages
                // the ranges had there.
                let prior = was.and_then(|file| file.ranges(&base));
                let ranges = Ranges::new(&lines, prior, position);
                let rebased = work
                    .rebased
                    .remove(&path)
                    .filter(|r| *r.base != *base)
                    .map(|r| {
                        let runs: Vec<_> = lines
                            .iter()
                            .zip(r.lines)
                            .map(|(from, to)| (to, ranges.first(from.start).unwrap_or(position)))
                            .collect();
                        (Arc::from(r.base), Ranges::aged(&runs))
                    });
                Coverage::Known {
                    base,
                    ranges,
                    rebased,
                }
            } else {
                Coverage::Unknown
            };
            let origin = work.origins.remove(&path);
            let source = origin.as_ref().and_then(|id| work.cherry_picks.get(id));
            let pushed = work
                .pushed
                .then(|| was.and_then(|file| file.pushed).unwrap_or(position));
            let queued = was
                .and_then(|file| file.queued.clone())
                .map(|queued| match &coverage {
                    Coverage::Known { base, .. } if *base != queued.base => Queued {
                        base: base.clone(),
                        lines_until: position,
                        ..queued
                    },
                    _ => queued,
                });
            next.insert(
                path,
                File {
                    picked: source.is_some(),
                    origin: source.cloned().or(origin),
                    coverage,
                    since: was.map_or(position, |file| file.since),
                    pushed,
                    queued,
                    stack: stack.clone(),
                    former: former.clone(),
                    checkout: checkout.clone(),
                },
            );
        }
        self.replace(session, position, work.report, next)
    }

    /// Remove an ineligible session at the service's expiry position. The
    /// service supplies the event ID and resubmits fresh work on return.
    pub fn expire(
        &mut self,
        session: &SessionId,
        position: u64,
        report: ReportId,
    ) -> Vec<(SessionId, Signal)> {
        self.replace(session, position, report, Files::new())
    }

    /// Sessions whose active work includes a path, for saying who an advice
    /// was about. Never a decision: a peer sharing the path's origin is
    /// listed too.
    pub fn editing<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a SessionId> {
        self.sessions
            .iter()
            .filter(move |(_, files)| files.contains_key(path))
            .map(|(id, _)| id)
    }

    /// Who was told to wait, and on which file it still changes.
    pub fn waiting(&self) -> BTreeSet<(SessionId, String)> {
        self.held
            .keys()
            .filter(|(id, path)| {
                self.sessions
                    .get(id)
                    .is_some_and(|files| files.contains_key(path))
            })
            .cloned()
            .collect()
    }

    /// Compute the current view without replaying deliveries. The position
    /// and report here are placeholders, never a delivery cursor.
    pub fn current(&self, session: &SessionId) -> Vec<Signal> {
        let mut signals = Vec::new();
        let Some(files) = self.sessions.get(session) else {
            return signals;
        };
        for (path, file) in files {
            // Compare against an empty previous set, retaining the actual
            // ages of this session's ranges even if it reported first.
            let mut decisions = self.decisions(session, path, None, Some(file));
            if let Some(entries) = decisions.remove(session) {
                let report = ReportId("current".into());
                let found = on_path(path, 0, &report, entries, self.labels(), None, false);
                signals.extend(found);
            }
        }
        signals
    }

    fn decisions<'a>(
        &'a self,
        session: &'a SessionId,
        path: &str,
        old: Option<&'a File>,
        new: Option<&'a File>,
    ) -> Decisions<'a> {
        let peers = self
            .sessions
            .iter()
            .filter(|(id, _)| *id != session)
            .filter_map(|(id, files)| Some((id, files.get(path)?)))
            .collect();
        Change {
            session,
            old,
            new,
            peers,
        }
        .decide()
    }

    fn replace(
        &mut self,
        session: &SessionId,
        position: u64,
        report: ReportId,
        next: Files,
    ) -> Vec<(SessionId, Signal)> {
        let prior = self.sessions.remove(session).unwrap_or_default();
        let mut next = next;
        let mut events = Vec::new();
        let mut held = Vec::new();
        let mut changed = Vec::new();
        let waited = self.held.clone();
        for path in prior.keys().chain(next.keys()).collect::<BTreeSet<_>>() {
            let old = prior.get(path);
            let new = next.get(path);
            if old == new {
                continue;
            }
            changed.push(path.clone());

            self.tally.meet(self.sessions.values(), path, old, new);
            for (to, decisions) in self.decisions(session, path, old, new) {
                let key = (to.clone(), path.clone());
                let leaders: BTreeSet<SessionId> = decisions
                    .iter()
                    .filter(|(advice, ..)| *advice == Advice::Yield)
                    .filter_map(|(.., other, _)| other.cloned())
                    .collect();
                let before = self.held.get(&key);
                let files = if to == session {
                    Some(&prior)
                } else {
                    self.sessions.get(to)
                };
                let already = waits(&waited, to, files);
                let labels = self.labels();
                for signal in on_path(path, position, &report, decisions, labels, before, already) {
                    events.push((to.clone(), signal));
                }
                held.push((key, leaders));
            }
        }
        for (key, leaders) in held {
            if leaders.is_empty() {
                self.held.remove(&key);
            } else {
                // Told to wait, a session takes its place in line here.
                let (to, path) = &key;
                let files = if to == session {
                    Some(&mut next)
                } else {
                    self.sessions.get_mut(to)
                };
                if let Some(file) = files.and_then(|files| files.get_mut(path))
                    && file.queued.is_none()
                    && let Coverage::Known { base, .. } = &file.coverage
                {
                    file.queued = Some(Queued {
                        at: position,
                        base: base.clone(),
                        lines_until: position,
                    });
                }
                self.held.insert(key, leaders);
            }
        }
        if next.is_empty() {
            self.names.remove(session);
            self.branches.remove(session);
            self.former.remove(session);
            self.heads.remove(session);
            self.held.retain(|(to, _), _| to != session);
        } else {
            self.sessions.insert(session.clone(), next);
        }
        for path in changed {
            self.keep_places(&path, &waited, position, &report, &mut events);
        }
        // Lines freed while a session still waits elsewhere ride along with
        // the wake that comes once nothing holds it.
        for (to, signal) in &mut events {
            signal.waiting |=
                signal.advice == Advice::Resume && waits(&self.held, to, self.sessions.get(to));
            if signal.advice == Advice::Yield && signal.pushed && !signal.rebase {
                signal.build_on = self.build_on(to, signal);
            }
        }
        self.tally.decide(&events);
        events
    }

    /// Of the pushed branches ahead of `to` and those its own is built on,
    /// when there are several, the one to build on: the one that holds all
    /// the others, if any does.
    fn build_on(&self, to: &SessionId, signal: &Signal) -> Option<BuildOn> {
        let files = self.sessions.get(to)?;
        let stack = |id: &SessionId| {
            let file = self.sessions.get(id)?.values().next()?;
            Some(file.stack.clone())
        };
        let own = stack(to)?;
        let pushed = |id: &SessionId| {
            self.sessions
                .get(id)
                .is_some_and(|files| files.values().any(|file| file.pushed.is_some()))
        };
        let ahead = self
            .held
            .iter()
            .filter(|((id, path), _)| id == to && files.contains_key(path))
            .flat_map(|(_, leaders)| leaders);
        let under = self
            .heads
            .iter()
            .filter(|&(id, head)| id != to && own.contains(head))
            .map(|(id, _)| id);
        let branches: BTreeSet<&SessionId> = ahead.chain(under).filter(|id| pushed(id)).collect();
        if branches.len() < 2 {
            return None;
        }
        let holds = |a: &SessionId, b: &SessionId| {
            a == b
                || self
                    .heads
                    .get(b)
                    .is_some_and(|head| stack(a).is_some_and(|stack| stack.contains(head)))
        };
        let Some(&top) = branches
            .iter()
            .find(|&&a| branches.iter().all(|&b| holds(a, b)))
        else {
            return Some(BuildOn::Neither);
        };
        let branch = self.branches.get(top);
        if branch == signal.branch.as_ref() && self.names.get(top) == signal.other.as_ref() {
            return Some(BuildOn::This);
        }
        branch
            .or_else(|| self.names.get(top))
            .cloned()
            .map(BuildOn::Other)
    }

    /// Where a branch that just landed changed lines other sessions change:
    /// each such session, the path and those lines, on a base the two
    /// compare on. The sessions on that branch are the landing itself.
    #[must_use]
    pub fn landed(&self, branch: &str) -> Vec<(SessionId, String, Lines)> {
        let landing = |id: &SessionId| self.branches.get(id).is_some_and(|name| name == branch);
        let mut out = Vec::new();
        let landed = self.sessions.iter().filter(|(id, _)| landing(id));
        for (path, file) in landed.flat_map(|(_, files)| files) {
            if is_lockfile(path) {
                continue;
            }
            for (peer, theirs) in self.sessions.iter().filter(|(id, _)| !landing(id)) {
                let Some((_, ours, others)) = theirs.get(path).and_then(|other| file.meet(other))
                else {
                    continue;
                };
                for lines in Ranges::segments([ours, others].into_iter()) {
                    let both =
                        ours.first(lines.start).is_some() && others.first(lines.start).is_some();
                    let told = (peer.clone(), path.clone(), lines);
                    if both && !out.contains(&told) {
                        out.push(told);
                    }
                }
            }
        }
        out
    }

    /// The sessions `to` waits for on a path now: those ahead of it.
    fn ahead(&self, to: &SessionId, path: &str) -> BTreeSet<SessionId> {
        let Some(file) = self.sessions.get(to).and_then(|files| files.get(path)) else {
            return BTreeSet::new();
        };
        let mut decisions = self.decisions(to, path, None, Some(file));
        decisions
            .remove(to)
            .unwrap_or_default()
            .into_iter()
            .filter(|(advice, ..)| *advice == Advice::Yield)
            .filter_map(|(.., other, _)| other.cloned())
            .collect()
    }

    /// Each session on a changed path keeps waiting for those it waited
    /// for that still change the file on another commit and are not now
    /// behind it. Once none is left, it is told to go on.
    fn keep_places(
        &mut self,
        path: &str,
        waited: &Held,
        position: u64,
        report: &ReportId,
        events: &mut Vec<(SessionId, Signal)>,
    ) {
        let on_path: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, files)| files.contains_key(path))
            .map(|(id, _)| id.clone())
            .collect();
        for to in on_path {
            let key = (to.clone(), path.to_owned());
            let was = waited.get(&key).cloned().unwrap_or_default();
            let mut now = self.ahead(&to, path);
            let mine = &self.sessions[&to][path];
            // Waiting for no one on the path frees every line of its own.
            let free: Vec<Option<Lines>> = match mine.views().next() {
                Some((_, ranges)) => ranges.runs().into_iter().map(Some).collect(),
                None => vec![None],
            };
            for leader in &was {
                let theirs = self.sessions.get(leader).and_then(|files| files.get(path));
                if theirs.is_some_and(|file| !file.shared(mine))
                    && !self.ahead(leader, path).contains(&to)
                {
                    now.insert(leader.clone());
                }
            }
            let resumed = events.iter().any(|(id, signal)| {
                *id == to && signal.path == path && signal.advice == Advice::Resume
            });
            if now.is_empty() && !was.is_empty() && !resumed {
                // Going on supersedes going first at the same moment.
                events.retain(|(id, signal)| {
                    *id != to || signal.path != path || signal.advice != Advice::Continue
                });
                events.extend(free.into_iter().map(|lines| {
                    let signal = Signal {
                        position,
                        report: report.clone(),
                        advice: Advice::Resume,
                        path: path.to_owned(),
                        lines,
                        other: None,
                        branch: None,
                        repeat: false,
                        rebase: false,
                        pushed: false,
                        waiting: false,
                        build_on: None,
                    };
                    (to.clone(), signal)
                }));
            }
            if now.is_empty() {
                self.held.remove(&key);
            } else {
                // Still waiting, it goes first on none of the file.
                events.retain(|(id, signal)| {
                    *id != to
                        || signal.path != path
                        || signal.advice != Advice::Continue
                        || signal.lines.is_some()
                });
                self.held.insert(key, now);
            }
        }
    }
}

struct Change<'a> {
    session: &'a SessionId,
    old: Option<&'a File>,
    new: Option<&'a File>,
    peers: Vec<(&'a SessionId, &'a File)>,
}

// The other session: on yields the leader, on path-wide advice the peer.
type Entries<'a> = Vec<(Advice, Option<Lines>, Option<&'a SessionId>, Lead)>;

/// What a yield says of the leader's branch.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Lead {
    /// The recipient built on it and it has changed: rebase onto it.
    rebase: bool,
    /// It is pushed: the recipient can build on it and land after it.
    pushed: bool,
    /// It was pushed just now, which wakes a session already waiting for it.
    news: bool,
}
type Decisions<'a> = BTreeMap<&'a SessionId, Entries<'a>>;

type Labels<'a> = (
    &'a BTreeMap<SessionId, String>,
    &'a BTreeMap<SessionId, String>,
);

fn on_path<'a>(
    path: &'a str,
    position: u64,
    report: &'a ReportId,
    entries: Entries<'a>,
    (names, branches): Labels<'a>,
    held: Option<&'a BTreeSet<SessionId>>,
    waits: bool,
) -> impl Iterator<Item = Signal> + 'a {
    entries
        .into_iter()
        .map(move |(advice, lines, other, lead)| {
            // A yield that asks nothing new of a session already waiting: not
            // to rebase, nor to build on a branch just pushed.
            let quiet = advice == Advice::Yield && !lead.rebase && !lead.news;
            Signal {
                position,
                report: report.clone(),
                advice,
                path: path.into(),
                lines,
                other: other.and_then(|id| names.get(id)).cloned(),
                branch: other.and_then(|id| branches.get(id)).cloned(),
                repeat: quiet && other.is_some_and(|id| held.is_some_and(|held| held.contains(id))),
                rebase: lead.rebase,
                pushed: lead.pushed,
                waiting: quiet && waits,
                build_on: None,
            }
        })
}

/// Whether `to` waits for anyone on a path it still changes.
fn waits(held: &Held, to: &SessionId, files: Option<&Files>) -> bool {
    files.is_some_and(|files| {
        held.keys()
            .any(|(id, path)| id == to && files.contains_key(path))
    })
}

impl<'a> Change<'a> {
    fn decide(&self) -> Decisions<'a> {
        let mut decisions = Decisions::new();
        // Recipients of order on a whole file now.
        let mut warned = BTreeSet::new();
        let mut whole = false;
        let mut bases = BTreeMap::<_, Vec<_>>::new();
        for &(id, peer) in &self.peers {
            // Order on the base this session meets the peer on, else on
            // the peer's own for its still-confirmed order.
            let meeting = self
                .new
                .into_iter()
                .chain(self.old)
                .find_map(|file| file.meet(peer))
                .map(|(base, _, ranges)| (base, ranges))
                .or_else(|| peer.views().next());
            if let Some((base, ranges)) = meeting {
                bases.entry(base).or_default().push((id, peer, ranges));
            }
            let encounter = |file: Option<&File>| {
                file.filter(|file| !file.shared(peer))
                    .map(|file| file.encounter(peer))
            };
            let (before, after) = (encounter(self.old), encounter(self.new));
            whole |= before == Some(Encounter::Whole) || after == Some(Encounter::Whole);
            // Only a new encounter is noted. On clearance the range decision
            // below supersedes a same-file note, and a session that waited
            // on a whole file keeps its place.
            if after != Some(Encounter::Note) || before.is_some() {
                continue;
            }
            for to in [self.session, id] {
                // Name the session on the other side: the first one, as
                // path-wide advice is one line however many there are.
                let other = if to == self.session { id } else { self.session };
                let entries = decisions.entry(to).or_default();
                if !entries
                    .iter()
                    .any(|&(a, lines, ..)| a == Advice::Note && lines.is_none())
                {
                    entries.push((Advice::Note, None, Some(other), Lead::default()));
                }
            }
        }
        if whole {
            self.whole(&mut warned, &mut decisions);
        }

        // Path-wide order supersedes all earlier ranges on replay. Include
        // still-confirmed order for its recipients at the same position, even
        // on a base the reporter cannot compare against.
        for (base, peers) in bases {
            self.order(base, &peers, &warned, &mut decisions);
        }
        self.hold_whole(&mut decisions);
        decisions
    }
}

#[cfg(test)]
mod testing;
#[cfg(test)]
mod tests;
