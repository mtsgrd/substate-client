//! Each participant compares its continuous coverage with the earliest
//! independent push on the segment: a line goes to the session that first
//! had it pushed, or that waited for it first. A session waiting its turn
//! keeps its place while it rebases; other sessions still editing never lead. Copies of one commit
//! do not compete. A branch built on an older version of another's never
//! leads it: it rebases onto the newer one first.
use super::{Advice, Change, Decisions, File, Ranges, SessionId};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
struct Member<'a> {
    id: &'a SessionId,
    file: &'a File,
    since: u64,
    /// Built on an older version of another member's branch.
    stale: bool,
}

impl<'a> Member<'a> {
    fn independent(self, peer: Self) -> bool {
        self.id != peer.id && !self.file.shared(peer.file)
    }

    /// When the segment was first both reported and pushed, or the session
    /// began waiting for it, whichever came first.
    fn pushed(&self) -> Option<u64> {
        self.place().map(|(at, _)| at)
    }

    /// The place, and whether it came only from waiting: a session queued
    /// by another's push comes after that push, at the same position.
    fn place(&self) -> Option<(u64, bool)> {
        if self.stale {
            return None;
        }
        let pushed = self.file.pushed.map(|since| since.max(self.since));
        let queued = self
            .file
            .queued
            .as_ref()
            .filter(|q| self.since <= q.lines_until)
            .map(|q| q.at);
        match (pushed, queued) {
            (Some(pushed), Some(queued)) if queued < pushed => Some((queued, true)),
            (Some(pushed), _) => Some((pushed, false)),
            (None, queued) => queued.map(|at| (at, true)),
        }
    }

    fn rank(&self) -> (u64, bool, u64, &'a SessionId) {
        let (at, queued) = self.place().unwrap_or((u64::MAX, true));
        (at, queued, self.since, self.id)
    }
}

/// The first member is a candidate for everyone except itself and copies
/// of its commit. All those exceptions have the same earliest independent
/// peer, so two minima suffice without enumerating every pair.
struct Order<'a> {
    first: Option<Member<'a>>,
    other: Option<Member<'a>>,
}

impl<'a> Order<'a> {
    fn new(peers: &[Member<'a>], reporter: Option<Member<'a>>) -> Self {
        let members = peers.iter().copied().chain(reporter);
        let first = members
            .clone()
            .filter(|m| m.pushed().is_some())
            .min_by_key(Member::rank);
        let other = first.and_then(|leader| {
            members
                .filter(|m| m.independent(leader))
                .min_by_key(Member::rank)
        });
        Self { first, other }
    }

    /// No leader means this member has no independent overlap.
    fn leader(&self, member: Member<'a>) -> Option<&'a SessionId> {
        let first = self.first?;
        if member.independent(first) {
            return Some(first.id);
        }
        // Only a pushed session leads: a copy of the leader still editing
        // waits for nobody else still editing.
        let other = self.other?;
        if member.rank() < other.rank() && member.pushed().is_some() {
            Some(member.id)
        } else {
            other.pushed().map(|_| other.id)
        }
    }
}

impl<'a> Change<'a> {
    pub(super) fn order(
        &self,
        base: &str,
        peers: &[(&'a SessionId, &'a File, &Ranges)],
        warned: &BTreeSet<&SessionId>,
        decisions: &mut Decisions<'a>,
    ) {
        let old = self.old.and_then(|f| f.ranges(base));
        let new = self.new.and_then(|f| f.ranges(base));
        let refresh = (new.is_some() && warned.contains(self.session))
            || peers.iter().any(|(id, _, _)| warned.contains(id));
        if old.is_none() && new.is_none() && (!refresh || peers.len() == 1) {
            return;
        }
        let ranges = old
            .into_iter()
            .chain(new)
            .chain(peers.iter().map(|(_, _, r)| *r));
        let mut members = Vec::with_capacity(peers.len());
        let mut last_leader = BTreeMap::new();
        for lines in Ranges::segments(ranges) {
            // Against every other session's file on this segment, either
            // version of the reporter's included.
            let stale = |id: &SessionId, file: &File| {
                peers.iter().any(|(peer, other, ranges)| {
                    peer != &id && ranges.first(lines.start).is_some() && file.stale(other)
                }) || (id != self.session
                    && [self.old, self.new]
                        .into_iter()
                        .flatten()
                        .any(|own| file.stale(own)))
            };
            let at = |file: Option<&'a File>, ranges: Option<&Ranges>| {
                let file = file?;
                Some(Member {
                    id: self.session,
                    file,
                    since: ranges?.first(lines.start)?,
                    stale: stale(self.session, file),
                })
            };
            let before = at(self.old, old);
            let after = at(self.new, new);
            // A dirty edit can preserve exactly the same range. A new
            // path-wide warning also needs unchanged segments.
            let evidence = |m: Member<'a>| (m.since, m.pushed(), &m.file.origin);
            if !refresh && before.map(evidence) == after.map(evidence) {
                continue;
            }

            members.clear();
            members.extend(peers.iter().filter_map(|&(id, file, ranges)| {
                Some(Member {
                    id,
                    file,
                    since: ranges.first(lines.start)?,
                    stale: stale(id, file),
                })
            }));
            let prior = Order::new(&members, before);
            let current = Order::new(&members, after);
            let mut send = |to: Member<'a>, was: Option<&'a SessionId>| {
                let leader = current.leader(to);
                // An additional waiter does not change the leader's advice.
                if was == leader && !warned.contains(to.id) {
                    return;
                }
                let advice = match leader {
                    // A session that waited behind another goes on now: that
                    // wakes it. Going first from the start only rides along.
                    Some(id) if id == to.id && was.is_some_and(|w| w != to.id) => Advice::Resume,
                    Some(id) if id == to.id => Advice::Continue,
                    Some(_) => Advice::Yield,
                    // Disappearing evidence alone cannot clear a dispute.
                    None if was.is_some_and(|id| id != to.id)
                        && (new.is_some() || self.new.is_none_or(|f| f.shared(to.file))) =>
                    {
                        Advice::Resume
                    }
                    _ => return,
                };
                let leader = leader.filter(|_| advice == Advice::Yield);
                let rebase = leader.is_some_and(|id| {
                    members
                        .iter()
                        .chain(&after)
                        .any(|m| m.id == id && to.file.stale(m.file))
                });
                let entries = decisions.entry(to.id).or_default();
                // Adjacent yields to different leaders clear independently.
                if last_leader.insert(to.id, leader) == Some(leader)
                    && let Some((last, Some(prev), _, was_rebase)) = entries.last_mut()
                    && *last == advice
                    && *was_rebase == rebase
                    && prev.end.checked_add(1) == Some(lines.start)
                {
                    prev.end = lines.end;
                } else {
                    entries.push((advice, Some(lines), leader, rebase));
                }
            };
            for &peer in &members {
                send(peer, prior.leader(peer));
            }
            if let Some(member) = after {
                send(member, before.and_then(|m| prior.leader(m)));
            }
        }
    }
}
