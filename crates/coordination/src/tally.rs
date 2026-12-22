//! Why pairs of sessions did or did not warn. Numbers only. The caller takes
//! them after each committed change, and discards what a replay produced.
use super::{Advice, Coordinator, File, Files, SessionId, Signal};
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
    /// No common line evidence, so only a possible overlap.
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
        let advice = self.path_advice(peer);
        if advice == Some(Advice::Note) {
            return None;
        }
        Some(if self.shared(peer) {
            if self.picked || peer.picked {
                Kind::Picked
            } else {
                Kind::Shared
            }
        } else if advice.is_some() {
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
    use super::*;
    use substate_protocol::{Lines, ReportId, WorkingSet};

    const NONE: Tally = Tally {
        shared: 0,
        picked: 0,
        independent: 0,
        unattributed: 0,
        incomparable: 0,
        decisions: 0,
    };

    fn work(base: &str, commit: Option<char>) -> WorkingSet {
        let lines = Lines {
            start: 1.try_into().unwrap(),
            end: 3.try_into().unwrap(),
        };
        WorkingSet {
            repository_name: None,
            task_title: None,
            session_name: None,
            insertions: Default::default(),
            git: None,
            cherry_picks: Default::default(),
            bases: Default::default(),
            rebased: Default::default(),
            pushed: true,
            branch: None,
            commits: Vec::new(),
            origins: commit
                .map(|c| ("a".to_owned(), c.to_string().repeat(40)))
                .into_iter()
                .collect(),
            report: ReportId("r".into()),
            base: base.into(),
            files: [("a".to_owned(), Some(vec![lines]))].into(),
        }
    }

    #[test]
    fn copied_work_stays_quiet_until_an_independent_edit() {
        let (one, two) = (SessionId("one".into()), SessionId("two".into()));
        let mut c = Coordinator::default();
        c.apply(&one, 1, work("base", Some('a')));
        let mut copy = work("base", Some('b'));
        copy.cherry_picks.insert("b".repeat(40), "a".repeat(40));
        assert!(c.apply(&two, 2, copy.clone()).is_empty());
        assert_eq!(c.take_tally(), Tally { picked: 1, ..NONE });
        assert!(c.apply(&two, 3, copy).is_empty());
        assert_eq!(c.take_tally(), NONE);
        assert_eq!(c.apply(&two, 4, work("base", None)).len(), 2);
        assert_eq!(c.take_tally().unattributed, 1);
    }

    #[test]
    fn evidence_is_counted_by_kind_once_per_change() {
        let (one, two) = (SessionId("1".into()), SessionId("2".into()));
        let mut c = Coordinator::default();
        c.apply(&one, 1, work("base", Some('a')));
        for (position, next, expected) in [
            (2, work("base", Some('a')), Tally { shared: 1, ..NONE }),
            (3, work("base", Some('a')), NONE),
            (
                4,
                work("base", Some('b')),
                Tally {
                    independent: 1,
                    decisions: 2,
                    ..NONE
                },
            ),
            // The same overlap with weaker evidence. No new advice.
            (
                5,
                work("base", None),
                Tally {
                    unattributed: 1,
                    ..NONE
                },
            ),
        ] {
            c.take_tally();
            c.apply(&two, position, next);
            assert_eq!(c.take_tally(), expected, "{position}");
        }
        c.apply(&two, 6, work("other", None));
        assert_eq!(c.take_tally().incomparable, 1);
        c.expire(&two, 7, ReportId("end".into()));
        assert_eq!(c.take_tally().incomparable, 0);
    }
}
