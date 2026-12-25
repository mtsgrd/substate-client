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
    use substate_testkit::{FILE, Unknown, Work, editing, lines, work};

    /// Use positions as handles here, so a row reads as (signal, event).
    fn rows(events: Vec<(Link, Event)>) -> Vec<(u64, Event)> {
        events
            .into_iter()
            .inspect(|(link, _)| assert_eq!(link.position, link.correlation))
            .map(|(link, event)| (link.correlation, event))
            .collect()
    }

    /// Advice on lines 2 to 5 of the file.
    fn signal(advice: Advice, position: u64) -> Signal {
        Signal {
            position,
            report: ReportId("private-wake".into()),
            advice,
            path: FILE.into(),
            lines: Some(lines(2..=5)),
            other: None,
            branch: None,
            repeat: false,
            rebase: false,
            pushed: false,
            waiting: false,
            build_on: None,
        }
    }

    /// Edits to just the lines the advice is about, and to others.
    fn disputed() -> WorkingSet {
        editing(2..=5)
    }

    fn elsewhere() -> WorkingSet {
        editing(6..=9)
    }

    /// Given this advice, at position 1, while its work was this.
    fn told(advice: Advice, work: &WorkingSet) -> Tracker {
        let mut tracker = Tracker::default();
        tracker.wake(&signal(advice, 1), work);
        tracker
    }

    impl Tracker {
        fn wake(&mut self, signal: &Signal, work: &WorkingSet) -> Vec<(u64, Event)> {
            rows(self.wake_with(signal, signal.position, work, |_, _, _| None))
        }

        /// What each of these says of the session, one after another.
        fn sees<const N: usize>(&mut self, works: [WorkingSet; N]) -> [Vec<(u64, Event)>; N] {
            works.map(|work| rows(self.observe_with(&work, |_, _, _| None)))
        }
    }

    #[test]
    fn only_a_change_on_the_disputed_lines_proves_an_edit() {
        for (advice, event) in [
            (Advice::Yield, Event::EditedAgain),
            (Advice::Continue, Event::EditedAgain),
            (Advice::Resume, Event::Resumed),
        ] {
            let mut session = told(advice, &editing(1..=3));
            let same = WorkingSet {
                report: ReportId("retry".into()),
                ..editing([3..=3, 1..=2, 2..=2])
            };
            let seen = session.sees([same, editing(1..=4), editing(1..=4)]);
            assert_eq!(seen, [vec![], vec![(1, event)], vec![]], "{advice:?}");
        }
    }

    #[test]
    fn work_on_other_lines_or_another_file_is_moving() {
        for next in [elsewhere(), disputed().and("other", 1..=1)] {
            let seen = told(Advice::Yield, &disputed()).sees([next]);
            assert_eq!(seen, [[(1, Event::Moved)]]);
        }
    }

    #[test]
    fn a_yield_is_cleared_though_the_session_moved() {
        let mut session = told(Advice::Yield, &disputed());
        session.sees([elsewhere()]);
        let cleared = session.wake(&signal(Advice::Resume, 2), &elsewhere());
        assert_eq!(cleared, [(1, Event::YieldCleared)]);
    }

    #[test]
    fn returning_to_the_lines_resumes_and_staying_away_does_not() {
        let mut session = told(Advice::Yield, &disputed());
        session.sees([elsewhere()]);
        session.wake(&signal(Advice::Resume, 2), &elsewhere());
        let resumed = vec![(2, Event::Resumed), (1, Event::Resumed)];
        let seen = session.sees([elsewhere(), disputed()]);
        assert_eq!(seen, [vec![], resumed]);
    }

    #[test]
    fn work_that_cannot_be_compared_claims_no_action() {
        for next in [disputed().on("changed"), editing(Unknown), editing(2..=3)] {
            let seen = told(Advice::Resume, &disputed()).sees([next]);
            assert_eq!(seen, [[(1, Event::Unknown)]]);
        }
    }

    #[test]
    fn advice_that_names_no_lines_claims_no_action() {
        let mut possible = signal(Advice::Possible, 1);
        possible.lines = None;
        let mut session = Tracker::default();
        session.wake(&possible, &disputed());
        assert_eq!(session.sees([work()]), [[(1, Event::Unknown)]]);
    }

    #[test]
    fn a_gap_ends_what_was_followed() {
        let mut session = told(Advice::Yield, &disputed());
        let [first, second] = [(); 2].map(|()| rows(session.gap()));
        assert_eq!([first, second], [vec![(1, Event::Unknown)], vec![]]);
        assert_eq!(session.sees([work()]), [[]]);
    }

    #[test]
    fn later_advice_replaces_what_was_followed() {
        for (first, second) in [
            (Advice::Continue, Advice::Resume),
            (Advice::Yield, Advice::Yield),
        ] {
            let mut session = told(first, &work());
            let replaced = session.wake(&signal(second, 2), &work());
            assert_eq!(replaced, [(1, Event::Superseded)], "{first:?}");
        }
    }

    #[test]
    fn a_note_replaces_nothing_and_no_identifier_is_exported() {
        let mut session = told(Advice::Resume, &work());
        session.wake(&signal(Advice::Note, 2), &work());
        let seen = serde_json::to_string(&session.sees([editing(2..=2)])).unwrap();
        assert_eq!(seen, r#"[[[1,"resumed"]]]"#);
    }

    #[test]
    fn a_yield_is_followed_past_the_first_move() {
        let seen = told(Advice::Yield, &disputed()).sees([
            editing([2..=5, 8..=9]),
            editing([2..=5, 8..=10]),
            editing(2..=6),
            work(),
            disputed(),
            work(),
        ]);
        let (moved, again) = (vec![(1, Event::Moved)], vec![(1, Event::EditedAgain)]);
        assert_eq!(seen, [moved, vec![], vec![], vec![], again, vec![]]);
    }

    #[test]
    fn a_yield_edited_again_waits_only_for_its_clearance() {
        let mut session = told(Advice::Yield, &disputed());
        session.sees([elsewhere(), disputed()]);
        let cleared = session.wake(&signal(Advice::Resume, 2), &disputed());
        let left = rows(session.gap());
        assert_eq!(cleared, [(1, Event::YieldCleared)]);
        assert_eq!(left, [(2, Event::Unknown), (1, Event::Unknown)]);
        assert!(session.pending.is_empty());
    }

    /// Other text on the disputed lines, for a look at them and no others.
    #[derive(PartialEq, Eq)]
    struct Text(u8);

    fn reads(text: u8) -> impl Fn(&str, &str, Lines) -> Option<Text> {
        move |base, path, range| {
            ((base, path, range) == ("main", FILE, lines(2..=5))).then_some(Text(text))
        }
    }

    #[test]
    fn a_change_within_the_same_lines_shows_in_their_text() {
        for (advice, event) in [
            (Advice::Continue, Event::EditedAgain),
            (Advice::Resume, Event::Resumed),
        ] {
            let mut session = Tracker::default();
            session.wake_with(&signal(advice, 1), 1, &disputed(), reads(1));
            let seen = [1, 2].map(|text| rows(session.observe_with(&disputed(), reads(text))));
            assert_eq!(seen, [vec![], vec![(1, event)]]);
        }
    }

    #[test]
    fn text_that_can_no_longer_be_read_claims_no_action() {
        let mut session = Tracker::default();
        session.wake_with(&signal(Advice::Resume, 1), 1, &disputed(), reads(1));
        let seen = rows(session.observe_with(&disputed(), |_, _, _| None));
        assert_eq!(seen, [(1, Event::Unknown)]);
    }
}
