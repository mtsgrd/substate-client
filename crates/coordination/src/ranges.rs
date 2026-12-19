//! Zero-based half-open offsets can represent even the last possible u32 line.
use std::collections::BTreeMap;
use std::num::NonZeroU32;
use substate_protocol::Lines;

/// At each boundary, the first report of the run starting there, or a gap.
/// Only active coverage has an age. Dropping and re-adding a line resets it.
#[derive(Default, PartialEq, Eq)]
pub(super) struct Ranges(BTreeMap<u32, Option<u64>>);

impl Ranges {
    pub(super) fn new(lines: Vec<Lines>, previous: Option<&Self>, position: u64) -> Self {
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

    pub(super) fn first(&self, line: NonZeroU32) -> Option<u64> {
        self.at(line.get() - 1)
    }

    fn at(&self, line: u32) -> Option<u64> {
        *self.0.range(..=line).next_back()?.1
    }

    pub(super) fn boundary_count(&self) -> usize {
        self.0.len()
    }

    pub(super) fn added_at(&self, position: u64) -> bool {
        self.0.values().any(|first| *first == Some(position))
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
