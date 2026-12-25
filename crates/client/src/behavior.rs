//! Local evidence after printed advice. Use one tracker per live session.
//! Keep only bounded, volatile observations. Only the signal's link and
//! protocol event leave this module, never a path, base or report ID.
//! A yield stays until later advice on its lines: moving elsewhere is not
//! the end of it, and a clearance is recorded against the yield it ends.
use std::collections::{BTreeMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use substate_protocol::{Advice, Lines, Signal, WorkingSet, diagnostics::Event};

/// Where a signal's later rows belong. The correlation is its own handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub position: u64,
    pub correlation: u64,
}

/// Use the observer's opaque hunk fingerprint for `F` when available.
/// A tracker without fingerprints can still compare changed-line coverage.
pub struct Tracker<F = ()> {
    keys: RandomState,
    pending: VecDeque<Watch<F>>,
}

impl<F> Default for Tracker<F> {
    fn default() -> Self {
        Self {
            keys: RandomState::new(),
            pending: VecDeque::new(),
        }
    }
}

struct Watch<F> {
    link: Link,
    advice: Advice,
    /// The first outcome of a yield, or nothing observed yet.
    moved: bool,
    /// Keep a finished yield only to recognise its clearance.
    settled: bool,
    /// The yields a clearance ended.
    ended: Vec<Link>,
    path: u64,
    lines: Option<Lines>,
    base: u64,
    snapshot: u64,
    coverage: Option<Coverage>,
    hunk: Option<F>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Coverage {
    count: u32,
    fingerprint: u64,
}

type Span = (u32, u32);

/// An ephemeral view of a snapshot. Ignore report IDs and differences in
/// ordering, segmentation and duplication of the same changed lines.
struct Snapshot<'a> {
    base: u64,
    fingerprint: u64,
    files: BTreeMap<u64, (&'a str, Option<Vec<Span>>)>,
}

fn normalize(lines: &[Lines]) -> Vec<Span> {
    let mut spans: Vec<_> = lines.iter().map(|r| (r.start.get(), r.end.get())).collect();
    spans.sort_unstable();
    spans.dedup_by(|next, previous| {
        if next.0 > previous.1.saturating_add(1) {
            return false;
        }
        previous.1 = previous.1.max(next.1);
        true
    });
    spans
}

impl<'a> Snapshot<'a> {
    fn new(keys: &RandomState, work: &'a WorkingSet) -> Self {
        let files = work
            .files
            .iter()
            .map(|(path, ranges)| {
                (
                    keys.hash_one(path),
                    (path.as_str(), ranges.as_deref().map(normalize)),
                )
            })
            .collect();
        Self {
            base: keys.hash_one(&work.base),
            fingerprint: keys.hash_one(&files),
            files,
        }
    }

    /// Missing from a full snapshot means zero coverage. A reported file
    /// with unavailable ranges cannot establish movement or resumption.
    fn coverage(&self, keys: &RandomState, path: u64, lines: Option<Lines>) -> Option<Coverage> {
        let lines = lines?;
        let ranges = match self.files.get(&path) {
            Some((_, ranges)) => ranges.as_deref()?,
            None => &[],
        };
        let covered: Vec<_> = ranges
            .iter()
            .filter_map(|&(start, end)| {
                let from = start.max(lines.start.get());
                let to = end.min(lines.end.get());
                (from <= to).then_some((from, to))
            })
            .collect();
        Some(Coverage {
            count: covered.iter().map(|(start, end)| end - start + 1).sum(),
            fingerprint: keys.hash_one(&covered),
        })
    }
}

impl<F: Eq> Tracker<F> {
    /// Start observing after successful output. More recent advice supersedes
    /// an older watch on the same disputed lines. Notes never arm a watch.
    pub fn wake_with(
        &mut self,
        signal: &Signal,
        correlation: u64,
        work: &WorkingSet,
        fingerprint: impl Fn(&str, &str, Lines) -> Option<F>,
    ) -> Vec<(Link, Event)> {
        let mut events = Vec::new();
        if signal.advice == Advice::Note {
            return events;
        }
        let path = self.keys.hash_one(&signal.path);
        let mut ended = Vec::new();
        self.pending.retain(|watch| {
            let separate = watch.path != path
                || match (watch.lines, signal.lines) {
                    (Some(a), Some(b)) => a.end < b.start || b.end < a.start,
                    _ => false,
                };
            if separate {
                return true;
            }
            if watch.advice == Advice::Yield && signal.advice == Advice::Resume {
                ended.push(watch.link);
                events.push((watch.link, Event::YieldCleared));
            } else if !watch.settled && !watch.moved {
                events.push((watch.link, Event::Superseded));
            }
            false
        });
        if self.pending.len() == crate::Recorder::LIMIT {
            self.pending.pop_front();
        }
        let view = Snapshot::new(&self.keys, work);
        self.pending.push_back(Watch {
            link: Link {
                position: signal.position,
                correlation,
            },
            advice: signal.advice,
            moved: false,
            settled: false,
            ended,
            path,
            lines: signal.lines,
            base: view.base,
            snapshot: view.fingerprint,
            coverage: view.coverage(&self.keys, path, signal.lines),
            hunk: signal
                .lines
                .and_then(|lines| fingerprint(&work.base, &signal.path, lines)),
        });
        events
    }

    /// Classify the first observable change after each wake, and for a yield
    /// also a return to the disputed lines. A rescan alone cannot prove an
    /// edit, even when it carries a new report ID.
    pub fn observe_with(
        &mut self,
        work: &WorkingSet,
        fingerprint: impl Fn(&str, &str, Lines) -> Option<F>,
    ) -> Vec<(Link, Event)> {
        if self.pending.iter().all(|watch| watch.settled) {
            return Vec::new();
        }
        let view = Snapshot::new(&self.keys, work);
        let mut events = Vec::new();
        self.pending.retain_mut(|watch| {
            if watch.settled {
                return true;
            }
            let hunk = watch.lines.and_then(|lines| {
                let (path, _) = view.files.get(&watch.path)?;
                fingerprint(&work.base, path, lines)
            });
            if watch.base == view.base && watch.snapshot == view.fingerprint && watch.hunk == hunk {
                return true;
            }
            let now = view.coverage(&self.keys, watch.path, watch.lines);
            let event = match (watch.coverage, now) {
                (Some(before), Some(after)) if watch.base == view.base => {
                    let edited = if watch.advice == Advice::Resume {
                        Event::Resumed
                    } else {
                        Event::EditedAgain
                    };
                    if after.count == 0 {
                        Event::Moved
                    } else if after.count < before.count {
                        // A partial withdrawal alone cannot prove a new edit.
                        Event::Unknown
                    } else if before != after {
                        edited
                    } else {
                        match (&watch.hunk, &hunk) {
                            (Some(a), Some(b)) if a != b => edited,
                            (None, Some(_)) | (Some(_), None) => Event::Unknown,
                            _ => Event::Moved,
                        }
                    }
                }
                _ => Event::Unknown,
            };
            let again = std::mem::replace(&mut watch.moved, event == Event::Moved);
            if !(again && watch.moved) {
                events.push((watch.link, event));
                events.extend(watch.ended.drain(..).map(|link| (link, event)));
            }
            if watch.advice != Advice::Yield {
                return false;
            }
            if watch.moved {
                watch.base = view.base;
                watch.snapshot = view.fingerprint;
                watch.coverage = now;
                watch.hunk = hunk;
            } else {
                watch.settled = true;
            }
            true
        });
        events
    }

    /// Never attribute a change across a known gap to an agent.
    pub fn gap(&mut self) -> Vec<(Link, Event)> {
        let mut events = Vec::new();
        self.pending.retain_mut(|watch| {
            if !std::mem::replace(&mut watch.settled, true) {
                events.push((watch.link, Event::Unknown));
                events.extend(watch.ended.drain(..).map(|link| (link, Event::Unknown)));
            }
            watch.advice == Advice::Yield
        });
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use substate_protocol::ReportId;

    const PATH: &str = "private/module.rs";

    /// Use positions as handles here, so a row reads as (signal, event).
    fn rows(events: Vec<(Link, Event)>) -> Vec<(u64, Event)> {
        events
            .into_iter()
            .inspect(|(link, _)| assert_eq!(link.position, link.correlation))
            .map(|(link, event)| (link.correlation, event))
            .collect()
    }

    impl Tracker {
        fn wake(&mut self, signal: &Signal, work: &WorkingSet) -> Vec<(u64, Event)> {
            rows(self.wake_with(signal, signal.position, work, |_, _, _| None))
        }

        fn observe(&mut self, work: &WorkingSet) -> Vec<(u64, Event)> {
            rows(self.observe_with(work, |_, _, _| None))
        }
    }

    fn lines(start: u32, end: u32) -> Lines {
        Lines {
            start: start.try_into().unwrap(),
            end: end.try_into().unwrap(),
        }
    }

    fn work(ranges: &[Lines]) -> WorkingSet {
        let mut files = BTreeMap::new();
        if !ranges.is_empty() {
            files.insert(PATH.into(), Some(ranges.to_vec()));
        }
        WorkingSet {
            repository_name: None,
            task_title: None,
            session_name: None,
            doing: None,
            tool: None,
            tool_session: None,
            insertions: Default::default(),
            git: None,
            cherry_picks: Default::default(),
            bases: Default::default(),
            rebased: Default::default(),
            landed: None,
            pushed: false,
            branch: None,
            default_branch: None,
            commits: Vec::new(),
            checkout: None,
            origins: Default::default(),
            report: ReportId("private-report".into()),
            base: "private-base".into(),
            files,
        }
    }

    fn signal(advice: Advice, position: u64) -> Signal {
        Signal {
            position,
            report: ReportId("private-wake".into()),
            advice,
            path: PATH.into(),
            lines: Some(lines(2, 5)),
            other: None,
            branch: None,
            repeat: false,
            rebase: false,
            pushed: false,
            waiting: false,
            build_on: None,
        }
    }

    #[test]
    fn only_a_change_in_disputed_coverage_can_prove_edits() {
        for (advice, event) in [
            (Advice::Yield, Event::EditedAgain),
            (Advice::Continue, Event::EditedAgain),
            (Advice::Resume, Event::Resumed),
        ] {
            let mut t = Tracker::default();
            t.wake(&signal(advice, 7), &work(&[lines(1, 3)]));
            let mut retry = work(&[lines(3, 3), lines(1, 2), lines(2, 2)]);
            retry.report = ReportId("retry".into());
            assert!(t.observe(&retry).is_empty());
            let next = work(&[lines(1, 4)]);
            assert_eq!(t.observe(&next), [(7, event)]);
            assert!(t.observe(&next).is_empty());
        }
    }

    #[test]
    fn moving_and_returning_are_separate_from_delivery() {
        let mut t = Tracker::default();
        let original = work(&[lines(2, 5)]);
        let elsewhere = work(&[lines(6, 9)]);
        t.wake(&signal(Advice::Yield, 1), &original);
        assert_eq!(t.observe(&elsewhere), [(1, Event::Moved)]);
        assert_eq!(
            t.wake(&signal(Advice::Resume, 2), &elsewhere),
            [(1, Event::YieldCleared)]
        );
        assert!(t.observe(&elsewhere).is_empty());
        assert_eq!(
            t.observe(&original),
            [(2, Event::Resumed), (1, Event::Resumed)]
        );

        t.wake(&signal(Advice::Yield, 3), &original);
        let mut other = original.clone();
        other.files.insert("other".into(), Some(vec![lines(1, 1)]));
        assert_eq!(t.observe(&other), [(3, Event::Moved)]);
    }

    #[test]
    fn a_gap_or_incomparable_lines_never_claim_action() {
        let mut t = Tracker::default();
        let current = work(&[lines(2, 5)]);
        let mut different_base = current.clone();
        different_base.base = "changed".into();
        let mut uncertain = current.clone();
        uncertain.files.insert(PATH.into(), None);
        for next in [different_base, uncertain, work(&[lines(2, 3)])] {
            t.wake(&signal(Advice::Resume, 4), &current);
            assert_eq!(t.observe(&next), [(4, Event::Unknown)]);
        }
        let mut possible = signal(Advice::Possible, 5);
        possible.lines = None;
        t.wake(&possible, &current);
        assert_eq!(t.observe(&work(&[])), [(5, Event::Unknown)]);
        t.wake(&signal(Advice::Yield, 6), &current);
        assert_eq!(rows(t.gap()), [(6, Event::Unknown)]);
        assert!(t.gap().is_empty());
        assert!(t.observe(&work(&[])).is_empty());
    }

    #[test]
    fn later_advice_replaces_a_watch_and_never_exports_identifiers() {
        let mut t = Tracker::default();
        let before = work(&[]);
        t.wake(&signal(Advice::Continue, 1), &before);
        assert_eq!(
            t.wake(&signal(Advice::Resume, 2), &before),
            [(1, Event::Superseded)]
        );
        t.wake(&signal(Advice::Note, 3), &before);
        let result = t.observe(&work(&[lines(2, 2)]));
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            r#"[[2,"resumed"]]"#
        );
    }

    #[test]
    fn a_yield_is_followed_past_the_first_move_until_later_advice() {
        let mut t = Tracker::default();
        let original = work(&[lines(2, 5)]);
        t.wake(&signal(Advice::Yield, 1), &original);
        for (next, expected) in [
            (work(&[lines(2, 5), lines(8, 9)]), &[(1, Event::Moved)][..]),
            (work(&[lines(2, 5), lines(8, 10)]), &[]),
            (work(&[lines(2, 6)]), &[]),
            (work(&[]), &[]),
            (original.clone(), &[(1, Event::EditedAgain)]),
            (work(&[]), &[]),
        ] {
            assert_eq!(t.observe(&next), expected);
        }
        // Already edited again. Only its clearance is still of interest.
        assert_eq!(
            t.wake(&signal(Advice::Resume, 2), &original),
            [(1, Event::YieldCleared)]
        );
        assert_eq!(rows(t.gap()), [(2, Event::Unknown), (1, Event::Unknown)]);
        assert!(t.pending.is_empty());
        t.wake(&signal(Advice::Yield, 3), &original);
        assert_eq!(
            t.wake(&signal(Advice::Yield, 4), &original),
            [(3, Event::Superseded)]
        );
    }

    #[test]
    fn same_hunk_changes_require_comparable_local_evidence() {
        #[derive(PartialEq, Eq)]
        struct Opaque(u8);
        let work = work(&[lines(2, 5)]);
        let mut t = Tracker::<Opaque>::default();
        for (advice, expected) in [
            (Advice::Continue, Event::EditedAgain),
            (Advice::Resume, Event::Resumed),
        ] {
            t.wake_with(&signal(advice, 7), 7, &work, |_, _, _| Some(Opaque(1)));
            assert!(t.observe_with(&work, |_, _, _| Some(Opaque(1))).is_empty());
            let actual = t.observe_with(&work, |base, path, range| {
                assert_eq!((base, path, range), (work.base.as_str(), PATH, lines(2, 5)));
                Some(Opaque(2))
            });
            assert_eq!(rows(actual), [(7, expected)]);
        }
        t.wake_with(&signal(Advice::Resume, 8), 8, &work, |_, _, _| {
            Some(Opaque(1))
        });
        assert_eq!(
            rows(t.observe_with(&work, |_, _, _| None)),
            [(8, Event::Unknown)]
        );
    }
}
