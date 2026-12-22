//! Name the base contents of an edited path by the last commit that changed
//! it as of the comparison base. Two checkouts whose merge-bases differ still
//! hold the same base file when they name the same commit, so their line
//! ranges are comparable. Only commit IDs enter a report, never object IDs.
use super::{Files, git, utf8};
use std::collections::BTreeMap;
use std::path::Path;
use substate_protocol::{Lines, Rebased};

/// One history walk a path. Later paths in a very large change go unnamed
/// and are compared by merge-base as before.
const LIMIT: usize = 256;

#[derive(Default)]
pub(super) struct Bases {
    base: String,
    /// None is a path the base does not hold.
    known: BTreeMap<String, Option<String>>,
}

impl Bases {
    /// History up to a commit never changes, so answers last as long as the
    /// base does. A failed walk is asked again on the next scan.
    pub(super) fn of(
        &mut self,
        root: &Path,
        base: &str,
        files: &Files,
    ) -> BTreeMap<String, String> {
        if self.base != base {
            *self = Self {
                base: base.into(),
                known: BTreeMap::new(),
            };
        }
        let mut found = BTreeMap::new();
        for (path, _) in files.iter().filter(|(_, lines)| lines.is_some()) {
            if !self.known.contains_key(path) {
                if self.known.len() >= LIMIT {
                    continue;
                }
                let Some(commit) = last_change(root, base, path) else {
                    continue;
                };
                self.known.insert(path.clone(), commit);
            }
            if let Some(Some(commit)) = self.known.get(path) {
                found.insert(path.clone(), commit.clone());
            }
        }
        found
    }
}

/// Each edited path whose contents the comparison branch has changed since
/// `base`, with its ranges mapped onto the branch's head. Sessions that
/// branched off at different times then compare. A failed diff maps none.
pub(super) fn rebased(
    root: &Path,
    base: &str,
    tip: &str,
    files: &Files,
    bases: &BTreeMap<String, String>,
    newer: &BTreeMap<String, String>,
) -> BTreeMap<String, Rebased> {
    newer
        .iter()
        .filter(|&(path, commit)| bases.get(path).is_some_and(|old| old != commit))
        .filter_map(|(path, commit)| {
            let ranges = files.get(path)?.as_ref()?;
            let changes = changes(root, base, tip, path)?;
            Some((
                path.clone(),
                Rebased {
                    base: commit.clone(),
                    lines: ranges.iter().map(|&r| map(r, &changes)).collect(),
                },
            ))
        })
        .collect()
}

/// A change to a file: old start and count, new start and count.
type Hunk = (u32, u32, u32, u32);

/// What the branch changed in one path. None is a failed diff.
fn changes(root: &Path, base: &str, tip: &str, path: &str) -> Option<Vec<Hunk>> {
    let result = git(root)
        .args([
            "--literal-pathspecs",
            "diff",
            "-U0",
            "--no-color",
            "--no-ext-diff",
            "--no-renames",
            base,
            tip,
            "--",
            path,
        ])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    utf8(&result.stdout)
        .ok()?
        .lines()
        .filter_map(|line| hunk(line.strip_prefix("@@ -")?))
        .map(Some)
        .collect()
}

fn hunk(header: &str) -> Option<Hunk> {
    let side = |spec: &str| -> Option<(u32, u32)> {
        let (start, count) = spec.split_once(',').unwrap_or((spec, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let mut parts = header.split(' ');
    let (a, b) = side(parts.next()?)?;
    let (c, d) = side(parts.next()?.strip_prefix('+')?)?;
    Some((a, b, c, d))
}

/// Base lines onto the branch's head: shifted by what the branch added
/// above them, and widened over any change the branch made inside them.
fn map(lines: Lines, hunks: &[Hunk]) -> Lines {
    let point = |line: u32, end: bool| -> u32 {
        let mut shift = 0i64;
        for &(a, b, c, d) in hunks {
            if b > 0 && a <= line && line < a + b {
                // Changed by the branch: the whole replacement.
                return if end && d > 0 { c + d - 1 } else { c.max(1) };
            }
            let before = if b == 0 { a < line } else { a + b <= line };
            if before {
                shift += i64::from(d) - i64::from(b);
            }
        }
        u32::try_from((i64::from(line) + shift).max(1)).unwrap_or(line)
    };
    let start = point(lines.start.get(), false);
    let end = point(lines.end.get(), true).max(start);
    Lines {
        start: start.try_into().unwrap_or(lines.start),
        end: end.try_into().unwrap_or(lines.end),
    }
}

/// The outer None is a failed walk.
fn last_change(root: &Path, base: &str, path: &str) -> Option<Option<String>> {
    let result = git(root)
        .args(["--literal-pathspecs", "rev-list", "-1", base, "--", path])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    let commit = utf8(&result.stdout).ok()?.trim_end();
    Some((!commit.is_empty()).then(|| commit.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(start: u32, end: u32) -> Lines {
        Lines {
            start: start.try_into().unwrap(),
            end: end.try_into().unwrap(),
        }
    }

    #[test]
    fn ranges_shift_past_additions_and_widen_over_changes_inside_them() {
        // Two lines added after line 2, line 10 replaced by three, line 20 removed.
        let changes = [(2, 0, 3, 2), (10, 1, 12, 3), (20, 1, 23, 0)];
        assert_eq!(map(lines(1, 2), &changes), lines(1, 2));
        assert_eq!(map(lines(3, 4), &changes), lines(5, 6));
        assert_eq!(map(lines(9, 11), &changes), lines(11, 15));
        assert_eq!(map(lines(10, 10), &changes), lines(12, 14));
        assert_eq!(map(lines(19, 21), &changes), lines(23, 24));
        assert_eq!(map(lines(20, 20), &changes), lines(23, 23));
        assert_eq!(map(lines(30, 30), &changes), lines(33, 33));
    }
}
