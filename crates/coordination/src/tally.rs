//! Why pairs of sessions did or did not warn. Numbers only. The caller takes
//! them after each committed change, and discards what a replay produced.
use super::{Advice, Coordinator, Encounter, File, Files, SessionId, Signal};
use std::collections::BTreeSet;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    /// Would have warned, but both sides carry the same commit.
    pub shared: u64,
    pub picked: u64,
    /// Overlapping ranges from two different commits.
    pub independent: u64,
    /// Overlapping ranges where a side has no commit of its own for the
    /// path: uncommitted, or a history that names no single commit.
    pub unattributed: u64,
    /// No common line evidence, so ordered as one stretch.
    pub incomparable: u64,
    /// Recipients given something to act on, at most once each per change.
    pub decisions: u64,
}

#[derive(PartialEq, Eq)]
enum Kind {
    Shared,
    Picked,
    Independent,
    Unattributed,
    Incomparable,
}

impl File {
    fn meeting(&self, peer: &Self) -> Option<Kind> {
        let encounter = self.encounter(peer);
        if encounter == Encounter::Note || self.same_checkout(peer) {
            return None;
        }
        Some(if self.shared(peer) {
            if self.picked || peer.picked {
                Kind::Picked
            } else {
                Kind::Shared
            }
        } else if encounter == Encounter::Whole {
            Kind::Incomparable
        } else if self.origin.is_some() && peer.origin.is_some() {
            Kind::Independent
        } else {
            Kind::Unattributed
        })
    }
}

impl Tally {
    /// Count a pair when its evidence changes, not on every report.
    pub(super) fn meet<'a>(
        &mut self,
        peers: impl Iterator<Item = &'a Files>,
        path: &str,
        old: Option<&File>,
        new: Option<&File>,
    ) {
        for peer in peers.filter_map(|files| files.get(path)) {
            let kind = new.and_then(|file| file.meeting(peer));
            if kind == old.and_then(|file| file.meeting(peer)) {
                continue;
            }
            match kind {
                Some(Kind::Picked) => self.picked += 1,
                Some(Kind::Shared) => self.shared += 1,
                Some(Kind::Independent) => self.independent += 1,
                Some(Kind::Unattributed) => self.unattributed += 1,
                Some(Kind::Incomparable) => self.incomparable += 1,
                None => {}
            }
        }
    }

    pub(super) fn decide(&mut self, events: &[(SessionId, Signal)]) {
        let recipients: BTreeSet<_> = events
            .iter()
            .filter(|(_, signal)| signal.advice != Advice::Note)
            .map(|(id, _)| id)
            .collect();
        self.decisions += recipients.len() as u64;
    }
}

impl Coordinator {
    pub fn take_tally(&mut self) -> Tally {
        std::mem::take(&mut self.tally)
    }
}

#[cfg(test)]
mod tests {
    use super::Tally;
    use crate::testing::{Team, team};
    use substate_protocol::WorkingSet;
    use substate_testkit::{Work, pushed, sha};

    /// `one` committed the file, and only what follows is counted.
    fn after_one() -> Team {
        team().commits("one", 'a', 1..=3).uncounted()
    }

    /// `two` holds `one`'s commit under another ID, as cherry-picked.
    fn picked(team: Team) -> Team {
        let copy = WorkingSet {
            cherry_picks: [(sha('b'), sha('a'))].into(),
            ..pushed(1..=3).committed('b')
        };
        team.reports("two", copy)
    }

    #[test]
    fn a_cherry_picked_commit_is_quiet_and_counted_once() {
        let once = picked(after_one());
        assert_eq!(once.told(), []);
        assert_eq!(
            once.clone().tally(),
            Tally {
                picked: 1,
                ..Tally::default()
            }
        );
        assert_eq!(picked(once.uncounted()).tally(), Tally::default());
    }

    #[test]
    fn an_edit_to_a_cherry_picked_commit_competes() {
        let edited = picked(after_one()).uncounted().pushes("two", 1..=3);
        assert_eq!(edited.told().len(), 2);
        assert_eq!(edited.tally().unattributed, 1);
    }

    #[test]
    fn evidence_is_counted_by_kind() {
        let none = Tally::default();
        for (work, kind) in [
            (pushed(1..=3).committed('a'), Tally { shared: 1, ..none }),
            (
                pushed(1..=3).committed('b'),
                Tally {
                    independent: 1,
                    decisions: 2,
                    ..none
                },
            ),
            (
                pushed(1..=3),
                Tally {
                    unattributed: 1,
                    decisions: 2,
                    ..none
                },
            ),
            (
                pushed(1..=3).on("other"),
                Tally {
                    incomparable: 1,
                    decisions: 2,
                    ..none
                },
            ),
        ] {
            assert_eq!(after_one().reports("two", work).tally(), kind);
        }
    }

    #[test]
    fn evidence_is_counted_once_per_change() {
        let shared = after_one().commits("two", 'a', 1..=3).uncounted();
        assert_eq!(shared.commits("two", 'a', 1..=3).tally(), Tally::default());
    }

    #[test]
    fn weaker_evidence_of_the_same_overlap_is_no_new_decision() {
        let independent = after_one().commits("two", 'b', 1..=3).uncounted();
        let weaker = Tally {
            unattributed: 1,
            ..Tally::default()
        };
        assert_eq!(independent.pushes("two", 1..=3).tally(), weaker);
    }

    #[test]
    fn leaving_counts_no_evidence() {
        let other = after_one().reports("two", pushed(1..=3).on("other"));
        assert_eq!(other.uncounted().leaves("two").tally().incomparable, 0);
    }
}
