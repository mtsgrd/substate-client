//! Advisory overlap decisions for one authorised scope. The service supplies
//! validated snapshots in stream order, decides liveness and delivers signals.
pub mod github;
pub mod groups;
pub mod keys;
pub mod memory;
mod order;
pub mod public;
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
    generated: BTreeSet<String>,
    tally: Tally,
}

type Files = BTreeMap<String, File>;

#[derive(PartialEq, Eq)]
struct File {
    origin: Option<String>,
    picked: bool,
    coverage: Coverage,
}

#[derive(PartialEq, Eq)]
enum Coverage {
    Generated,
    Unknown,
    Known { base: Arc<str>, ranges: Ranges },
}

impl File {
    // Only positive evidence can rule out a pair. Two dirty paths both
    // lack an origin and still need to be compared.
    fn shared(&self, peer: &Self) -> bool {
        self.origin.is_some() && self.origin == peer.origin
    }

    fn ranges(&self, comparison: &str) -> Option<&Ranges> {
        match &self.coverage {
            Coverage::Known { base, ranges } if base.as_ref() == comparison => Some(ranges),
            _ => None,
        }
    }

    fn comparable<'a>(&'a self, peer: &'a Self) -> Option<(&'a Ranges, &'a Ranges)> {
        let Coverage::Known { base, ranges } = &self.coverage else {
            return None;
        };
        Some((ranges, peer.ranges(base)?))
    }

    /// Confirmed intersections are ordered together across all participants.
    fn path_advice(&self, peer: &Self) -> Option<Advice> {
        if matches!(self.coverage, Coverage::Generated)
            || matches!(peer.coverage, Coverage::Generated)
        {
            Some(Advice::Note)
        } else if let Some((ranges, other)) = self.comparable(peer) {
            (!ranges.overlaps(other)).then_some(Advice::Note)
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

    /// Replace a session's entire working set. An empty set clears its work.
    pub fn apply(
        &mut self,
        session: &SessionId,
        position: u64,
        mut work: WorkingSet,
    ) -> Vec<(SessionId, Signal)> {
        let base: Arc<str> = work.base.into();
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
                let prior = previous
                    .and_then(|files| files.get(&path))
                    .and_then(|file| file.ranges(&base));
                Coverage::Known {
                    base,
                    ranges: Ranges::new(lines, prior, position),
                }
            } else {
                Coverage::Unknown
            };
            let origin = work.origins.remove(&path);
            let source = origin.as_ref().and_then(|id| work.cherry_picks.get(id));
            next.insert(
                path,
                File {
                    picked: source.is_some(),
                    origin: source.cloned().or(origin),
                    coverage,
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
                signals.extend(on_path(path, 0, &ReportId("current".into()), entries));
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
        let mut events = Vec::new();
        for path in prior.keys().chain(next.keys()).collect::<BTreeSet<_>>() {
            let old = prior.get(path);
            let new = next.get(path);
            if old == new {
                continue;
            }

            self.tally.meet(self.sessions.values(), path, old, new);
            for (to, decisions) in self.decisions(session, path, old, new) {
                for signal in on_path(path, position, &report, decisions) {
                    events.push((to.clone(), signal));
                }
            }
        }
        if !next.is_empty() {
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

type Entries = Vec<(Advice, Option<Lines>)>;
type Decisions<'a> = BTreeMap<&'a SessionId, Entries>;

fn on_path(
    path: &str,
    position: u64,
    report: &ReportId,
    entries: Entries,
) -> impl Iterator<Item = Signal> {
    entries.into_iter().map(move |(advice, lines)| Signal {
        position,
        report: report.clone(),
        advice,
        path: path.into(),
        lines,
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
            if let Coverage::Known { base, ranges } = &peer.coverage {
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
                let entries = decisions.entry(to).or_default();
                if !entries.contains(&(advice, None)) {
                    entries.push((advice, None));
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
