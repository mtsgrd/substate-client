//! Keep the latest advice on each part of a path for one recipient.
//! The caller owns the stream cursor independently of the retained signals.
use crate::{Advice, Lines, Signal};
use std::collections::BTreeMap;

/// Coalesce unacknowledged signals in service order, before deferring notes.
/// Keep each surviving fragment's original position and report ID. A path-wide
/// warning supersedes older ranges, but can coexist with confirmed advice at
/// the same position when several sessions share a file.
pub fn coalesce(signals: Vec<Signal>) -> Vec<Signal> {
    if signals.len() < 2 {
        return signals;
    }
    let mut paths = BTreeMap::<String, PathState>::new();
    let mut kept = Vec::new();
    for signal in signals.into_iter().rev() {
        let path = paths.entry(signal.path.clone()).or_default();
        if signal.advice == Advice::Note {
            // A note is independent of the order on disputed lines.
            if !path.note {
                path.note = true;
                kept.push(signal);
            }
            continue;
        }

        let latest = *path.latest.get_or_insert(signal.position);
        if path
            .warning
            .is_some_and(|position| position > signal.position)
        {
            continue;
        }
        let Some(lines) = signal.lines else {
            if path.warning.is_none() && latest == signal.position {
                kept.push(signal.clone());
            }
            path.warning = Some(signal.position);
            continue;
        };
        path.take(lines, |part| {
            kept.push(Signal {
                lines: Some(part),
                ..signal.clone()
            });
        });
    }
    kept.reverse();
    kept
}

#[derive(Default)]
struct PathState {
    latest: Option<u64>,
    warning: Option<u64>,
    note: bool,
    remaining: Option<BTreeMap<u32, u32>>,
}

impl PathState {
    /// Walk unclaimed intervals from right to left, splitting at both ends.
    /// Zero-based half-open offsets avoid overflowing on the last u32 line.
    fn take(&mut self, lines: Lines, mut emit: impl FnMut(Lines)) {
        let remaining = self
            .remaining
            .get_or_insert_with(|| BTreeMap::from([(0, u32::MAX)]));
        let from = lines.start.get() - 1;
        let to = lines.end.get();
        while let Some((&start, &end)) = remaining.range(..to).next_back() {
            if end <= from {
                break;
            }
            remaining.remove(&start);
            if start < from {
                remaining.insert(start, from);
            }
            if end > to {
                remaining.insert(to, end);
            }
            emit(Lines {
                start: (start.max(from) + 1).try_into().unwrap(),
                end: end.min(to).try_into().unwrap(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ReportId;
    use Advice::*;

    fn signal(position: u64, advice: Advice, span: Option<(u32, u32)>) -> Signal {
        Signal {
            position,
            report: ReportId(position.to_string()),
            advice,
            path: "one".into(),
            lines: span.map(|(start, end)| Lines {
                start: start.try_into().unwrap(),
                end: end.try_into().unwrap(),
            }),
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
    fn only_superseded_parts_are_replaced_in_stream_order() {
        let max = u32::MAX;
        let mut other = signal(2, Continue, Some((1, max)));
        other.path = "two".into();
        let pending = vec![
            signal(1, Yield, Some((1, max))),
            other.clone(),
            signal(3, Resume, Some((3, 10))),
            signal(4, Continue, Some((7, 8))),
            signal(5, Yield, Some((max, max))),
        ];
        let result = coalesce(pending);
        assert_eq!(
            result,
            [
                signal(1, Yield, Some((1, 2))),
                signal(1, Yield, Some((11, max - 1))),
                other,
                signal(3, Resume, Some((3, 6))),
                signal(3, Resume, Some((9, 10))),
                signal(4, Continue, Some((7, 8))),
                signal(5, Yield, Some((max, max))),
            ]
        );
        assert_eq!(coalesce(result.clone()), result);
    }

    #[test]
    fn uncertainty_replaces_stale_order_but_not_simultaneous_decisions() {
        let warning = signal(2, Possible, None);
        let same_change = signal(2, Continue, Some((1, 2)));
        for pair in [[&warning, &same_change], [&same_change, &warning]] {
            let pair = pair.map(Clone::clone);
            let mut pending = vec![signal(1, Yield, Some((1, 9)))];
            pending.extend(pair.clone());
            assert_eq!(coalesce(pending), pair);
        }
    }

    #[test]
    fn a_current_order_replaces_uncertainty_and_what_came_before_it() {
        let current = signal(3, Yield, Some((3, 4)));
        let before = [signal(1, Continue, Some((1, 8))), signal(2, Possible, None)];
        let pending = before.into_iter().chain([current.clone()]).collect();
        assert_eq!(coalesce(pending), [current]);
    }

    #[test]
    fn retain_the_latest_note_separately_from_advice() {
        let note = signal(3, Note, None);
        let resume = signal(4, Resume, Some((2, 2)));
        let old = signal(2, Yield, Some((2, 2)));
        assert_eq!(
            coalesce(vec![
                signal(1, Note, None),
                old,
                note.clone(),
                resume.clone()
            ]),
            [note, resume]
        );
    }
}
