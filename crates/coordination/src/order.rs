//! Each participant compares its continuous coverage with the earliest
//! independent push on the segment: a line goes to the session that first
//! had it pushed, as CI lands a pushed branch first whoever waited. Among
//! sessions yet to push, it goes to the one that began waiting first, which
//! keeps that place while it rebases; other sessions still editing never
//! lead. Copies of one commit do not compete. A branch built on an older version of another's never
//! leads it: it rebases onto the newer one first. A session that waits keeps
//! its place while the one ahead only moves its lines within the file: it
//! goes on once that one lands or leaves the file.
use super::{Advice, Change, Decisions, Encounter, File, Lead, Ranges, SessionId};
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

    /// When the segment was first both reported and pushed, or else when
    /// the session began waiting for it.
    fn pushed(&self) -> Option<u64> {
        self.place().map(|(at, _)| at)
    }

    /// The place, and whether it comes only from waiting: a pushed branch
    /// goes ahead of every session yet to push, and a session queued by
    /// another's push comes after that push, at the same position.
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
            (Some(pushed), _) => Some((pushed, false)),
            (None, queued) => queued.map(|at| (at, true)),
        }
    }

    fn rank(&self) -> (bool, u64, u64, &'a SessionId) {
        let (at, queued) = self.place().unwrap_or((u64::MAX, true));
        (queued, at, self.since, self.id)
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
    /// A session's file on the path after this report, if it still has one.
    fn file_of(&self, id: &SessionId) -> Option<&'a File> {
        if id == self.session {
            self.new
        } else {
            self.peers
                .iter()
                .find(|(peer, _)| *peer == id)
                .map(|&(_, file)| file)
        }
    }

    /// The reporter's branch, pushed just now: those waiting for it can
    /// build on it. Judged on the whole file, as lines coming back onto a
    /// stretch from elsewhere in it are no news.
    fn just_pushed(&self) -> bool {
        let pushed = |f: Option<&File>| f.is_some_and(|f| f.pushed.is_some());
        pushed(self.new) && !pushed(self.old)
    }

    /// The one ahead left these lines, or can't be compared on them, but
    /// still changes the file on another commit: whoever waited for it
    /// keeps waiting.
    fn away(
        &self,
        to: Member<'a>,
        id: &SessionId,
        members: &[Member<'a>],
        after: Option<Member<'a>>,
    ) -> bool {
        self.file_of(id).is_some_and(|file| !file.shared(to.file))
            && !members.iter().chain(&after).any(|m| m.id == id)
    }

    /// The one ahead of `to` on a file whose lines can't be compared with
    /// others': the whole file is one stretch, ranked as lines are. The
    /// reporter's file is as given, from before or after this change.
    fn whole_leader(&self, to: &'a SessionId, reporter: Option<&'a File>) -> Option<&'a SessionId> {
        let files: Vec<_> = self
            .peers
            .iter()
            .copied()
            .chain(reporter.map(|file| (self.session, file)))
            .collect();
        let &(_, mine) = files.iter().find(|(id, _)| *id == to)?;
        let rivals: Vec<_> = files
            .iter()
            .copied()
            .filter(|&(id, file)| {
                id != to && !file.shared(mine) && mine.encounter(file) == Encounter::Whole
            })
            .collect();
        let member = |(id, file): (&'a SessionId, &'a File)| Member {
            id,
            file,
            since: file.began(),
            stale: rivals
                .iter()
                .chain([&(to, mine)])
                .any(|&(other, theirs)| other != id && file.stale(theirs)),
        };
        let me = member((to, mine));
        let members: Vec<_> = rivals.iter().copied().map(member).collect();
        Order::new(&members, Some(me)).leader(me)
    }

    fn lead(&self, to: &SessionId, leader: &SessionId, news: bool) -> Lead {
        let theirs = self.file_of(leader);
        Lead {
            rebase: self
                .file_of(to)
                .zip(theirs)
                .is_some_and(|(m, t)| m.stale(t)),
            pushed: theirs.is_some_and(|file| file.pushed.is_some()),
            news,
        }
    }

    /// Tell each session on a file whose lines it can't compare with
    /// another's when its place there changes. One that waited, or now
    /// does, is told its line order afresh, superseding the old wait.
    /// Going on after waiting is the hold's to say, once the one ahead
    /// lands or leaves the file.
    pub(super) fn whole(
        &self,
        warned: &mut BTreeSet<&'a SessionId>,
        decisions: &mut Decisions<'a>,
    ) {
        let just_pushed = self.just_pushed();
        let reporter = self.new.map(|_| self.session);
        for to in reporter
            .into_iter()
            .chain(self.peers.iter().map(|&(id, _)| id))
        {
            let before = self.whole_leader(to, self.old);
            let after = self.whole_leader(to, self.new);
            let news = just_pushed && after == Some(self.session) && to != self.session;
            if before == after && !news {
                continue;
            }
            if after.is_some() || before.is_some_and(|id| id != to) {
                warned.insert(to);
            }
            let entry = match after {
                Some(leader) if leader != to => (
                    Advice::Yield,
                    None,
                    Some(leader),
                    self.lead(to, leader, news),
                ),
                // Going first only rides along.
                Some(_) if before.is_none() => (Advice::Continue, None, None, Lead::default()),
                _ => continue,
            };
            decisions.entry(to).or_default().push(entry);
        }
    }

    /// One waiting for another on a whole file waits on all of it: it goes
    /// first nowhere in the file, and its wait comes with any advice on
    /// its lines, which would otherwise supersede it. One waiting on some
    /// of its lines doesn't go first on the whole file.
    pub(super) fn hold_whole(&self, decisions: &mut Decisions<'a>) {
        for (&to, entries) in decisions.iter_mut() {
            if let Some(leader) = self.whole_leader(to, self.new).filter(|&id| id != to) {
                entries.retain(|&(advice, ..)| advice == Advice::Yield);
                if !entries.iter().any(|&(_, lines, ..)| lines.is_none()) {
                    let lead = self.lead(to, leader, false);
                    entries.insert(0, (Advice::Yield, None, Some(leader), lead));
                }
            } else if entries.iter().any(|&(advice, ..)| advice == Advice::Yield) {
                entries
                    .retain(|&(advice, lines, ..)| advice != Advice::Continue || lines.is_some());
            }
        }
    }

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
            // A session's file, when its ranges cover the segment.
            let member = |id: &'a SessionId, file: &'a File, ranges: &Ranges| {
                Some(Member {
                    id,
                    file,
                    since: ranges.first(lines.start)?,
                    stale: stale(id, file),
                })
            };
            let reporter = |file: Option<&'a File>, ranges| member(self.session, file?, ranges?);
            let before = reporter(self.old, old);
            let after = reporter(self.new, new);
            // A dirty edit can preserve exactly the same range. A new
            // path-wide warning also needs unchanged segments.
            let evidence = |m: Member<'a>| (m.since, m.pushed(), &m.file.origin);
            if !refresh && before.map(evidence) == after.map(evidence) {
                continue;
            }

            members.clear();
            members.extend(
                peers
                    .iter()
                    .filter_map(|&(id, file, ranges)| member(id, file, ranges)),
            );
            let prior = Order::new(&members, before);
            let current = Order::new(&members, after);
            let just_pushed = self.just_pushed();
            let mut send = |to: Member<'a>, was: Option<&'a SessionId>| {
                let leader = current.leader(to);
                if leader.is_none_or(|id| id == to.id)
                    && was.is_some_and(|id| id != to.id && self.away(to, id, &members, after))
                {
                    return;
                }
                let news = just_pushed && leader == Some(self.session) && to.id != self.session;
                // An additional waiter does not change the leader's advice.
                if was == leader && !warned.contains(to.id) && !news {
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
                let of_leader = |test: &dyn Fn(&Member<'a>) -> bool| {
                    leader.is_some_and(|id| {
                        members.iter().chain(&after).any(|m| m.id == id && test(m))
                    })
                };
                let lead = Lead {
                    rebase: of_leader(&|m| to.file.stale(m.file)),
                    pushed: of_leader(&|m| m.file.pushed.is_some()),
                    news: news && advice == Advice::Yield,
                };
                let entries = decisions.entry(to.id).or_default();
                // Adjacent yields to different leaders clear independently.
                if last_leader.insert(to.id, leader) == Some(leader)
                    && let Some((last, Some(prev), _, was_lead)) = entries.last_mut()
                    && *last == advice
                    && *was_lead == lead
                    && prev.end.checked_add(1) == Some(lines.start)
                {
                    prev.end = lines.end;
                } else {
                    entries.push((advice, Some(lines), leader, lead));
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
