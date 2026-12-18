//! Name the base contents of an edited path by the last commit that changed
//! it as of the comparison base. Two checkouts whose merge-bases differ still
//! hold the same base file when they name the same commit, so their line
//! ranges are comparable. Only commit IDs enter a report, never object IDs.
use super::{Files, git, utf8};
use std::collections::BTreeMap;
use std::path::Path;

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
