//! Zero-based half-open offsets can represent even the last possible u32 line.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use substate_protocol::Lines;

/// At each boundary, the first report of the run starting there, or a gap.
/// Only active coverage has an age. Dropping and re-adding a line resets it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Ranges(BTreeMap<u32, Option<u64>>);

impl Ranges {
    pub(super) fn new(lines: &[Lines], previous: Option<&Self>, position: u64) -> Self {
        // Count coverage because a snapshot can contain overlapping, out-of-order
        // or repeated ranges. Split at old boundaries to preserve continuous runs.
        let mut edges = BTreeMap::<u32, i64>::new();
        for r in lines {
            *edges.entry(r.start.get() - 1).or_default() += 1;
            *edges.entry(r.end.get()).or_default() -= 1;
        }
        if let Some(old) = previous {
            for line in old.boundaries() {
                edges.entry(line).or_default();
            }
        }

        let mut result = Self::default();
        let mut depth = 0;
        let mut last = None;
        for (line, delta) in edges {
            depth += delta;
            let first = (depth > 0).then(|| previous.and_then(|r| r.at(line)).unwrap_or(position));
            if first != last {
                result.0.insert(line, first);
                last = first;
            }
        }
        result
    }

    /// Runs that keep the ages they had elsewhere: each line takes the
    /// earliest age of the runs that cover it.
    pub(super) fn aged(runs: &[(Lines, u64)]) -> Self {
        let mut edges: Vec<u32> = runs
            .iter()
            .flat_map(|(r, _)| [r.start.get() - 1, r.end.get()])
            .collect();
        edges.sort_unstable();
        edges.dedup();
        let mut result = Self::default();
        let mut last = None;
        for line in edges {
            let first = runs
                .iter()
                .filter(|(r, _)| r.start.get() - 1 <= line && line < r.end.get())
                .map(|&(_, age)| age)
                .min();
            if first != last {
                result.0.insert(line, first);
                last = first;
            }
        }
        result
    }

    /// The covered lines as maximal runs, whatever their ages.
    pub(super) fn runs(&self) -> Vec<Lines> {
        let mut runs = Vec::new();
        let mut start = None;
        for (&line, first) in &self.0 {
            match (start, first.is_some()) {
                (None, true) => start = Some(line),
                (Some(from), false) => {
                    runs.push(Lines {
                        start: (from + 1).try_into().unwrap(),
                        end: line.try_into().unwrap(),
                    });
                    start = None;
                }
                _ => {}
            }
        }
        runs
    }

    /// The age of the oldest covered line.
    pub(super) fn oldest(&self) -> Option<u64> {
        self.0.values().flatten().copied().min()
    }

    pub(super) fn first(&self, line: NonZeroU32) -> Option<u64> {
        self.at(line.get() - 1)
    }

    fn at(&self, line: u32) -> Option<u64> {
        *self.0.range(..=line).next_back()?.1
    }

    fn boundaries(&self) -> impl Iterator<Item = u32> + '_ {
        self.0.keys().copied()
    }

    /// Membership and report order are constant between successive edges.
    pub(super) fn segments<'a>(
        ranges: impl Iterator<Item = &'a Self>,
    ) -> impl Iterator<Item = Lines> {
        let mut edges: Vec<_> = ranges.flat_map(Self::boundaries).collect();
        edges.sort_unstable();
        edges.dedup();
        let mut edges = edges.into_iter();
        let mut start = edges.next().unwrap_or_default();
        edges.map(move |end| {
            let lines = Lines {
                start: (start + 1).try_into().unwrap(),
                end: end.try_into().unwrap(),
            };
            start = end;
            lines
        })
    }

    pub(super) fn overlaps(&self, other: &Self) -> bool {
        // Any intersection begins at the start of one of the two runs.
        let starts_inside = |a: &Self, b: &Self| {
            a.0.iter()
                .any(|(&line, first)| first.is_some() && b.at(line).is_some())
        };
        starts_inside(self, other) || starts_inside(other, self)
    }
}
