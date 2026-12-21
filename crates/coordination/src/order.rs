//! Each participant compares its continuous coverage with the earliest
//! independent report on the segment. Copies of one commit do not compete.
use super::{Advice, Change, Decisions, File, Ranges, SessionId};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
struct Member<'a> {
    id: &'a SessionId,
    file: &'a File,
    since: u64,
}

impl<'a> Member<'a> {
    fn independent(self, peer: Self) -> bool {
        self.id != peer.id && !self.file.shared(peer.file)
    }

    fn rank(&self) -> (u64, &'a SessionId) {
        (self.since, self.id)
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
        let first = members.clone().min_by_key(Member::rank);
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
        let other = self.other?;
        Some(if member.rank() < other.rank() {
            member.id
        } else {
            other.id
        })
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
            let at = |file, ranges: Option<&Ranges>| {
                Some(Member {
                    id: self.session,
                    file: file?,
                    since: ranges?.first(lines.start)?,
                })
            };
            let before = at(self.old, old);
            let after = at(self.new, new);
            // A dirty edit can preserve exactly the same range. A new
            // path-wide warning also needs unchanged segments.
            let evidence = |m: Member<'a>| (m.since, &m.file.origin);
            if !refresh && before.map(evidence) == after.map(evidence) {
                continue;
            }

            members.clear();
            members.extend(peers.iter().filter_map(|&(id, file, ranges)| {
                Some(Member {
                    id,
                    file,
                    since: ranges.first(lines.start)?,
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
                let entries = decisions.entry(to.id).or_default();
                // Adjacent yields to different leaders clear independently.
                if last_leader.insert(to.id, leader) == Some(leader)
                    && let Some((last, Some(prev), _)) = entries.last_mut()
                    && *last == advice
                    && prev.end.checked_add(1) == Some(lines.start)
                {
                    prev.end = lines.end;
                } else {
                    let leader = leader.filter(|_| advice == Advice::Yield);
                    entries.push((advice, Some(lines), leader));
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
