//! Advisory overlap decisions for one authorised scope. The service supplies
//! validated snapshots in stream order, decides liveness and delivers signals.
pub mod github;
pub mod groups;
pub mod keys;
pub mod memory;
mod order;
mod ranges;
pub mod routing;
mod tally;

pub use memory::Memory;

use ranges::Ranges;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use substate_protocol::{Advice, Lines, ReportId, SessionId, Signal, WorkingSet};
pub use tally::Tally;

/// Tracks only active work. Use one instance per repository and audience.
/// Advice never prevents a session from changing its reported lines.
#[derive(Default)]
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
    held: BTreeMap<(SessionId, String), BTreeSet<SessionId>>,
    generated: BTreeSet<String>,
    tally: Tally,
}

type Files = BTreeMap<String, File>;

/// A session's place in line on a path, for the lines it had then.
#[derive(Clone, PartialEq, Eq)]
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

#[derive(PartialEq, Eq)]
struct File {
    origin: Option<String>,
    picked: bool,
    coverage: Coverage,
    /// Since when the session's branch has been pushed as it stands.
    pushed: Option<u64>,
    /// Since when the session has waited its turn here. It keeps that place
    /// while it rebases and pushes again, until its work leaves the path.
    queued: Option<Queued>,
    /// The session's commits beyond its base.
    stack: Arc<BTreeSet<String>>,
    /// Commits the session's branch has held and since dropped.
    former: Arc<BTreeSet<String>>,
}

#[derive(PartialEq, Eq)]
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
        !self.stack.is_disjoint(&peer.former)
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
        self.origin.is_some() && self.origin == peer.origin
            || holds(self, &peer.origin)
            || holds(peer, &self.origin)
    }

    /// The ranges on each base they are known for, the reported one first.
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

    /// Confirmed intersections are ordered together across all participants.
    fn path_advice(&self, peer: &Self) -> Option<Advice> {
        if matches!(self.coverage, Coverage::Generated)
            || matches!(peer.coverage, Coverage::Generated)
        {
            Some(Advice::Note)
        } else if let Some((ranges, other)) = self.comparable(peer) {
            // Shared lines are ordered once one side has pushed. Until
            // then, both carry on and the first to push goes first.
            let ordered = self.placed() || peer.placed();
            (!ranges.overlaps(other) || !ordered).then_some(Advice::Note)
        } else {
            Some(Advice::Possible)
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
        let stack: Arc<BTreeSet<String>> =
            Arc::new(std::mem::take(&mut work.commits).into_iter().collect());
        let base: Arc<str> = work.base.into();
        let former = self.dropped(session, &stack);
        let previous = self.sessions.get(session);
        let mut next = Files::new();
        for (path, lines) in work.files {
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
                let prior = previous
                    .and_then(|files| files.get(&path))
                    .and_then(|file| file.ranges(&base));
                let ranges = Ranges::new(lines.clone(), prior, position);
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
            let pushed = work.pushed.then(|| {
                previous
                    .and_then(|files| files.get(&path))
                    .and_then(|file| file.pushed)
                    .unwrap_or(position)
            });
            let queued = previous
                .and_then(|files| files.get(&path))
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
                    pushed,
                    queued,
                    stack: stack.clone(),
                    former: former.clone(),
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
                signals.extend(on_path(path, 0, &report, entries, self.labels(), None));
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
        for path in prior.keys().chain(next.keys()).collect::<BTreeSet<_>>() {
            let old = prior.get(path);
            let new = next.get(path);
            if old == new {
                continue;
            }

            self.tally.meet(self.sessions.values(), path, old, new);
            for (to, decisions) in self.decisions(session, path, old, new) {
                let key = (to.clone(), path.clone());
                let leaders: BTreeSet<SessionId> = decisions
                    .iter()
                    .filter(|(advice, ..)| *advice == Advice::Yield)
                    .filter_map(|(.., other, _)| other.cloned())
                    .collect();
                let before = self.held.get(&key);
                for signal in on_path(path, position, &report, decisions, self.labels(), before) {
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
            self.held.retain(|(to, _), _| to != session);
        } else {
            self.sessions.insert(session.clone(), next);
        }
        self.tally.decide(&events);
        events
    }
}

struct Change<'a> {
    session: &'a SessionId,
    old: Option<&'a File>,
    new: Option<&'a File>,
    peers: Vec<(&'a SessionId, &'a File)>,
}

// The other session: on yields the leader, on path-wide advice the peer.
// The flag marks a yield to a branch the recipient must rebase onto.
type Entries<'a> = Vec<(Advice, Option<Lines>, Option<&'a SessionId>, bool)>;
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
) -> impl Iterator<Item = Signal> + 'a {
    entries
        .into_iter()
        .map(move |(advice, lines, other, rebase)| Signal {
            position,
            report: report.clone(),
            advice,
            path: path.into(),
            lines,
            other: other.and_then(|id| names.get(id)).cloned(),
            branch: other.and_then(|id| branches.get(id)).cloned(),
            // The recipient waits already, but not yet to rebase.
            repeat: advice == Advice::Yield
                && !rebase
                && other.is_some_and(|id| held.is_some_and(|held| held.contains(id))),
            rebase,
        })
}

impl<'a> Change<'a> {
    // Possible is path-wide. Another independent, incomparable peer already
    // warns this recipient. Generated paths never reach this check.
    fn already_warned(&self, to: &SessionId, file: &File) -> bool {
        self.peers
            .iter()
            .any(|&(id, peer)| id != to && !file.shared(peer) && file.comparable(peer).is_none())
    }

    fn decide(&self) -> Decisions<'a> {
        let mut decisions = Decisions::new();
        let mut warned = BTreeSet::new();
        let mut reporter_warned = None;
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
            let Some(advice) = self
                .new
                .filter(|new| !new.shared(peer))
                .and_then(|new| new.path_advice(peer))
            else {
                continue;
            };
            let mut confirmed = false;
            if let Some(old) = self.old.filter(|old| !old.shared(peer)) {
                let previous = old.path_advice(peer);
                confirmed = previous.is_none();
                // On clearance the range decision below supersedes a same-file
                // note, which would otherwise linger until the next wake.
                if previous == Some(advice) || (confirmed && advice == Advice::Note) {
                    continue;
                }
            }
            for to in [self.session, id] {
                if advice == Advice::Possible {
                    let ongoing = if to == self.session {
                        *reporter_warned.get_or_insert_with(|| {
                            self.old.is_some_and(|old| self.already_warned(to, old))
                        })
                    } else {
                        self.already_warned(to, peer)
                    };
                    // Losing confirmed order must still supersede it on replay.
                    if ongoing && !confirmed {
                        continue;
                    }
                    warned.insert(to);
                }
                // Name the session on the other side: the first one, as
                // path-wide advice is one line however many there are.
                let other = if to == self.session { id } else { self.session };
                let entries = decisions.entry(to).or_default();
                if !entries
                    .iter()
                    .any(|&(a, lines, ..)| a == advice && lines.is_none())
                {
                    entries.push((advice, None, Some(other), false));
                }
            }
        }

        // A path-wide warning supersedes all earlier ranges on replay. Include
        // still-confirmed order for its recipients at the same position, even
        // on a base the reporter cannot compare against.
        for (base, peers) in bases {
            self.order(base, &peers, &warned, &mut decisions);
        }
        decisions
    }
}

#[cfg(test)]
mod tests;
