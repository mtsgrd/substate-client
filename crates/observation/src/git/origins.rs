//! Attribute clean paths only when their history identifies a unique commit.
//! Index object IDs check local cleanliness. Only commit IDs enter a report.
mod graph;

use super::{Files, git, utf8};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

type Origins = BTreeMap<String, String>;

#[derive(Default)]
pub(super) struct History {
    head: String,
    base: String,
    scan: Scan,
}

#[derive(Default)]
struct Scan {
    /// Paths whose current entry comes from one commit.
    changes: BTreeMap<String, Change>,
    /// Every path that any scanned commit touched.
    touched: BTreeSet<String>,
    /// False if commits were left out, so an untouched path proves nothing.
    complete: bool,
}

/// What a reported path has instead of contents. A path in neither set has
/// a history that names no single commit, or could not be read.
#[derive(Default)]
pub(super) struct Evidence {
    pub origins: Origins,
    /// Local only. Edits that no commit holds yet.
    pub dirty: BTreeSet<String>,
}

struct Change {
    commit: String,
    mode: String,
    object: String,
}

impl History {
    pub(super) fn clean(&mut self, root: &Path, base: &str, head: &str, files: &Files) -> Evidence {
        if files.is_empty() || head == base {
            return Evidence {
                origins: Origins::new(),
                dirty: files.keys().cloned().collect(),
            };
        }
        // Reuse immutable history across editor events. Always check both
        // the index and disk again, including when only the index changed.
        if self.head != head || self.base != base {
            let Some(scan) = graph::history(root, base, head) else {
                return Evidence::default();
            };
            *self = Self {
                head: head.into(),
                base: base.into(),
                scan,
            };
        }
        let candidates = files
            .keys()
            .filter_map(|path| {
                self.scan
                    .changes
                    .get(path)
                    .map(|change| (path.as_str(), change))
            })
            .collect();
        let Some(origins) = clean_paths(root, candidates) else {
            return Evidence::default();
        };
        let scan = &self.scan;
        let dirty = files
            .keys()
            .filter(|&path| !origins.contains_key(path))
            .filter(|&path| {
                scan.changes.contains_key(path) || (scan.complete && !scan.touched.contains(path))
            })
            .cloned()
            .collect();
        Evidence { origins, dirty }
    }
}

fn clean_paths(root: &Path, mut paths: BTreeMap<&str, &Change>) -> Option<Origins> {
    let mut origins = Origins::new();
    if paths.is_empty() {
        return Some(origins);
    }
    // A committed deletion can be shadowed by an untracked or ignored
    // file. Require absence on disk as well as absence from the index.
    for (&path, change) in &paths {
        if change.mode == "000000"
            && root
                .join(path)
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            origins.insert(path.to_owned(), change.commit.clone());
        }
    }
    let output = git(root)
        .args([
            "--literal-pathspecs",
            "ls-files",
            "-z",
            "-v",
            "--stage",
            "--cached",
            "--modified",
            "--",
        ])
        .args(paths.keys())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // H marks a normal tracked entry. A dirty file has a second C row;
    // conflicts, skip-worktree and assume-unchanged also disqualify it.
    for row in utf8(&output.stdout).ok()?.split_terminator('\0') {
        let (info, path) = row.split_once('\t')?;
        let Some(change) = paths.get(path) else {
            continue;
        };
        let mut values = info.split_ascii_whitespace();
        if values.next()? == "H"
            && matches!(change.mode.as_str(), "100644" | "100755" | "120000")
            && values.next()? == change.mode
            && values.next()? == change.object
            && values.next()? == "0"
        {
            origins.insert(path.to_owned(), change.commit.clone());
        } else {
            paths.remove(path);
            origins.remove(path);
        }
    }
    Some(origins)
}
